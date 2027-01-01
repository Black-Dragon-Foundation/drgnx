//! A session's life in `asession` (runtime.db): the one store of its [`Row`] (docs/develop/hub.md, "A session's
//! life").  A write lands only over an older version (`rev`), so a late write never takes a session back; a delivered
//! wake leaves the `wake` table in the transaction that writes the row holding its prompt; a row that does not read back is
//! `Ended(Unreadable)`, never a default.
//!
//! The row's columns (in `asession`'s own table, `vitni::runtime_db`): `life` (the [`Life`] as JSON; none: a row from before the store, which starts
//! as a new session's), `since`, `turn`, `holds`, `queue`, `relaunches` (JSON), `rev`, and `ended_at` (an ended
//! session's `at`, what [`unlist_ended`] reads).  `meta` keeps the session's notes (its topic note, design document
//! and module env), read back at its relaunch, and what the Agents panel keeps of it (docs/develop/agents-panel.md):
//! `label` (name, number, sign), `project`, `start_request`, `unlisted` and `deleting`.

use super::super::queue::Queue;
use super::life::{EndReason, Holds, Life, Row, Stamp, TurnMark};
use crate::agent_names as names;
use serde::{Deserialize, Serialize};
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

/// The `queue` column: the queue, and beside its own fields that no prompt of the session ever reached an agent and the
/// number of its last turn. The version before this one reads the queue and ignores both. A column without the word is of
/// a session that was told, or of a version that did not say, and what is not known must not end a session; one without
/// the number counts from 0.
#[derive(Serialize)]
struct Kept<'a> {
    #[serde(flatten)]
    queue: &'a Queue,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    never_told: bool,
    turns: u64,
}

#[derive(Default, Deserialize)]
struct KeptWord {
    #[serde(default)]
    never_told: bool,
    #[serde(default)]
    turns: u64,
}

/// Whether MARK alone says that a prompt reached the agent.
fn says_told(mark: TurnMark) -> bool {
    matches!(
        mark,
        TurnMark::Sent | TurnMark::Cancelling | TurnMark::Interrupted
    )
}

/// A row from its columns: one that does not parse is `Ended(Unreadable)`, with the version it had.
fn row_of((life, since, turn, holds, queue, relaunches, rev): Cols) -> Row {
    let rev = rev.map_or(0, |r| r.max(0) as u64);
    let since = since.map_or(0, |s| s.max(0) as Stamp);
    let Some(life) = life else {
        return Row { rev, ..Row::new() };
    };
    let parsed = (|| -> Result<Row, serde_json::Error> {
        let turn = match turn {
            Some(t) => serde_json::from_str::<TurnMark>(&t)?,
            None => TurnMark::Idle,
        };
        let word = match &queue {
            Some(q) => serde_json::from_str::<KeptWord>(q)?,
            None => KeptWord::default(),
        };
        Ok(Row {
            life: serde_json::from_str::<Life>(&life)?,
            since,
            turn,
            turns: word.turns,
            told: !word.never_told || says_told(turn),
            holds: match holds {
                Some(h) => serde_json::from_str::<Holds>(&h)?,
                None => Holds::new(),
            },
            queue: match queue {
                Some(q) => {
                    let mut queue = serde_json::from_str::<Queue>(&q)?;
                    queue.number_unnumbered();
                    queue
                }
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

/// ROW as SID's, when its version is newer than the one kept (false: a newer one is there, or no such session).  WAKE:
/// the job whose prompt the row holds now; its `wake` row goes in the same transaction (a newer row kept holds it
/// too: it was taken after).
pub async fn write(
    db: &urdr::Handle,
    sid: &str,
    row: &Row,
    wake: Option<&str>,
) -> Result<bool, urdr::Error> {
    let ended_at = match &row.life {
        Life::Ended { at, .. } => Some(*at as i64),
        _ => None,
    };
    let cols = (
        json(&row.life)?,
        row.since as i64,
        json(&row.turn)?,
        json(&row.holds)?,
        json(&Kept {
            queue: &row.queue,
            never_told: !row.told,
            turns: row.turns,
        })?,
        json(&row.relaunches)?,
        row.rev as i64,
        ended_at,
        sid.to_owned(),
    );
    let wake = wake.map(str::to_owned);
    db.write(move |c| {
        let sid = cols.8.clone();
        let landed = c.execute(
            "update asession set life = ?1, since = ?2, turn = ?3, holds = ?4, queue = ?5, relaunches = ?6, \
             rev = ?7, ended_at = ?8 where sid = ?9 and (rev is null or rev < ?7)",
            cols,
        )? == 1;
        if let Some(job) = wake {
            c.execute(
                "delete from wake where job = ?1 and session = ?2 \
                 and exists (select 1 from asession where sid = ?2)",
                (job, sid),
            )?;
        }
        Ok(landed)
    })
    .await
}

/// What a start records of a session ([`record`]).
pub struct Record {
    pub sid: String,
    pub name: String,
    pub profile: String,
    pub role: String,
    pub cwd: String,
    pub task: Option<String>,
    pub job: Option<String>,
    pub acp: String,
    /// drgnx held the agent's lock at this start (the column `enforced`): what the permissions gate reads at a hub's
    /// next start for a session it did not start itself. False until the launch is done.
    pub locked: bool,
    pub parent: Option<String>,
    pub at: f64,
}

/// REC kept as its session's row: an upsert, not a replace (the row keeps what others set on it, such as the machine the
/// user moved it to, and its life).
pub async fn record(db: &urdr::Handle, rec: Record) -> Result<(), urdr::Error> {
    db.write(move |c| {
        c.execute(
            "insert into asession(sid, name, profile, role, cwd, task, job, acp, enforced, parent, at) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) on conflict(sid) do update set \
             name = excluded.name, profile = excluded.profile, role = excluded.role, cwd = excluded.cwd, \
             task = excluded.task, job = excluded.job, acp = excluded.acp, enforced = excluded.enforced, \
             parent = excluded.parent, at = excluded.at",
            (
                rec.sid,
                rec.name,
                rec.profile,
                rec.role,
                rec.cwd,
                rec.task,
                rec.job,
                rec.acp,
                i64::from(rec.locked),
                rec.parent,
                rec.at,
            ),
        )?;
        Ok(())
    })
    .await
}

/// REC kept before its launch opens the session's socket: the row the socket's role is read from at its first bind
/// (F6). A row that is there (a start again on a kept id) keeps all but who the session is (its role, folder and
/// profile); [`record`] writes the rest once the launch is done.  With NAMING, a row with no label gets its name,
/// number, sign, project and start request in the same write, so a number is never given twice.
pub async fn record_first(
    db: &urdr::Handle,
    rec: Record,
    naming: Option<Naming>,
) -> Result<(), urdr::Error> {
    record_noted(db, rec, naming, None).await
}

/// [`record_first`], with NOTES ([`write_meta`]) in the same write: nothing reads the row without them.
pub(crate) async fn record_noted(
    db: &urdr::Handle,
    rec: Record,
    naming: Option<Naming>,
    notes: Option<Value>,
) -> Result<(), urdr::Error> {
    db.write(move |c| {
        let sid = rec.sid.clone();
        c.execute(
            "insert into asession(sid, name, profile, role, cwd, task, job, acp, enforced, parent, at) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) on conflict(sid) do update set \
             profile = excluded.profile, role = excluded.role, cwd = excluded.cwd, enforced = excluded.enforced",
            (
                rec.sid,
                rec.name,
                rec.profile,
                rec.role,
                rec.cwd,
                rec.task,
                rec.job,
                rec.acp,
                i64::from(rec.locked),
                rec.parent,
                rec.at,
            ),
        )?;
        if let Some(naming) = naming {
            label_row(c, &sid, naming)?;
        }
        if let Some(notes) = notes {
            c.execute(
                "update asession set meta = json_patch(coalesce(meta, '{}'), ?2) where sid = ?1",
                (&sid, notes.to_string()),
            )?;
        }
        Ok(())
    })
    .await
}

/// What names a session's row in the list of agents.
pub struct Naming {
    pub project: String,
    pub base: String,
    /// `agents/start`'s `request`.
    pub request: Option<String>,
}

/// SID's row gets its label (and project and start request), unless it has one: its number and sign are chosen among
/// the rows of its project that are in the list, in the transaction of C.
pub fn label_row(c: &urdr::Connection, sid: &str, naming: Naming) -> Result<(), urdr::Error> {
    let mut q = c.prepare(
        "select json_extract(meta, '$.label') from asession where sid != ?1 \
         and json_extract(meta, '$.project') = ?2 and coalesce(json_extract(meta, '$.unlisted'), 0) = 0",
    )?;
    let others = q
        .query_map((sid, &naming.project), |r| r.get::<_, Option<String>>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let others: Vec<names::Label> = others
        .into_iter()
        .flatten()
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect();
    let label = names::label(&naming.base, &others);
    let mut patch = serde_json::json!({"label": label, "project": naming.project});
    if let Some(request) = naming.request {
        patch["start_request"] = Value::String(request);
    }
    c.execute(
        "update asession set meta = json_patch(coalesce(meta, '{}'), ?2) \
         where sid = ?1 and json_extract(meta, '$.label') is null",
        (sid, patch.to_string()),
    )?;
    Ok(())
}

/// SID's row, which may have left the list, is in it again. It keeps its number, unless a listed row of its project has
/// that one now: then it gets a free one.
pub async fn relist(db: &urdr::Handle, sid: &str) -> Result<(), urdr::Error> {
    let sid = sid.to_owned();
    db.write(move |c| {
        let mut q = c.prepare(
            "select json_extract(a.meta, '$.label.base'), json_extract(a.meta, '$.project'), exists ( \
             select 1 from asession o where o.sid != a.sid \
             and json_extract(o.meta, '$.project') = json_extract(a.meta, '$.project') \
             and coalesce(json_extract(o.meta, '$.unlisted'), 0) = 0 \
             and json_extract(o.meta, '$.label.base') = json_extract(a.meta, '$.label.base') \
             and json_extract(o.meta, '$.label.number') = json_extract(a.meta, '$.label.number')) \
             from asession a where a.sid = ?1 and json_extract(a.meta, '$.unlisted') = 1",
        )?;
        let found = q
            .query_map([&sid], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .next()
            .transpose()?;
        let Some((base, project, taken)) = found else {
            return Ok(());
        };
        c.execute(
            "update asession set meta = json_remove(meta, '$.unlisted') where sid = ?1",
            [&sid],
        )?;
        if let (Some(base), Some(project), true) = (base, project, taken) {
            c.execute(
                "update asession set meta = json_remove(meta, '$.label') where sid = ?1",
                [&sid],
            )?;
            let request = None;
            label_row(
                c,
                &sid,
                Naming {
                    project,
                    base,
                    request,
                },
            )?;
        }
        Ok(())
    })
    .await
}

/// Who session SID is as its row says: its role (`chat`, `worker`, `manager`; none when not set) and its profile. None
/// when there is no row. The one source of a session's role for its sockets and its tools' checks (F6).
pub async fn recorded_who(
    db: &urdr::Handle,
    sid: &str,
) -> Result<Option<(Option<String>, String)>, urdr::Error> {
    let s = sid.to_owned();
    db.read(move |c| {
        let mut q = c.prepare("select role, profile from asession where sid = ?1")?;
        let mut rows = q.query_map([&s], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.next().transpose()?)
    })
    .await
}

/// SID's recorded role is ROLE (the user made it a manager).
pub async fn set_role(db: &urdr::Handle, sid: &str, role: &str) -> Result<(), urdr::Error> {
    let (s, r) = (sid.to_owned(), role.to_owned());
    db.write(move |c| Ok(c.execute("update asession set role = ?2 where sid = ?1", (s, r))?))
        .await?;
    Ok(())
}

/// What a manager delegated to worker SID (CELLS, as JSON) kept, as of AT: the one row of its delegation.
pub async fn keep_delegation(
    db: &urdr::Handle,
    sid: &str,
    cells: String,
    at: f64,
) -> Result<(), urdr::Error> {
    let s = sid.to_owned();
    db.write(move |c| {
        c.execute(
            "insert or replace into delegation(sid, cells, at) values (?1, ?2, ?3)",
            (s, cells, at),
        )?;
        Ok(())
    })
    .await
}

/// The machine session SID's next jobs go to (`Auto`, `local` or a runner's name), kept with its row (none: the
/// session has no row).
pub async fn set_machine(db: &urdr::Handle, sid: &str, machine: &str) -> Result<(), urdr::Error> {
    let (s, m) = (sid.to_owned(), machine.to_owned());
    db.write(move |c| {
        c.execute("update asession set machine = ?2 where sid = ?1", (s, m))?;
        Ok(())
    })
    .await
}

/// The rows of a session that never started, gone: its row and its delegation.
pub async fn delete_session(db: &urdr::Handle, sid: &str) -> Result<(), urdr::Error> {
    let s = sid.to_owned();
    db.write(move |c| {
        c.execute("delete from delegation where sid = ?1", [&s])?;
        c.execute("delete from asession where sid = ?1", [&s])?;
        Ok(())
    })
    .await
}

/// What SID's end leaves behind in `runtime.db`, gone in one transaction: the wakes of its jobs.  Its row stays, the
/// tombstone, and its delegation stays with it: a card, a job or a merge of an ended worker is judged by the same cells
/// as before its end.
pub async fn end_rows(db: &urdr::Handle, sid: &str) -> Result<(), urdr::Error> {
    let sid = sid.to_owned();
    db.write(move |c| {
        c.execute("delete from wake where session = ?1", [&sid])?;
        Ok(())
    })
    .await
}

/// The sessions that ended before BEFORE leave the list (their rows and conversations stay): their ids.
pub async fn unlist_ended(db: &urdr::Handle, before: Stamp) -> Result<Vec<String>, urdr::Error> {
    let before = before as i64;
    db.write(move |c| {
        let mut q = c.prepare(
            "update asession set meta = json_set(coalesce(meta, '{}'), '$.unlisted', json('true')) \
             where ended_at < ?1 and coalesce(json_extract(meta, '$.unlisted'), 0) = 0 returning sid",
        )?;
        let ids = q
            .query_map([before], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    })
    .await
}

/// SID's notes (its topic note, design document and module env) kept for its relaunch; what else `meta` holds stays.
pub async fn write_meta(db: &urdr::Handle, sid: &str, meta: &Value) -> Result<(), urdr::Error> {
    let (sid, meta) = (sid.to_owned(), meta.to_string());
    db.write(move |c| {
        c.execute(
            "update asession set meta = json_patch(coalesce(meta, '{}'), ?2) where sid = ?1",
            (sid, meta),
        )?;
        Ok(())
    })
    .await
}

/// A row as the list of agents reads it.
pub struct Listed {
    pub rec: super::Row,
    pub row: Row,
    pub meta: Value,
}

/// The rows with their `meta`: every row, or those still in the list (ONLY_LISTED), oldest first.
pub async fn listed(db: &urdr::Handle, only_listed: bool) -> Result<Vec<Listed>, urdr::Error> {
    db.read(move |c| {
        let filter = if only_listed {
            "where coalesce(json_extract(meta, '$.unlisted'), 0) = 0 \
             and coalesce(json_extract(meta, '$.deleting'), 0) = 0"
        } else {
            ""
        };
        let mut q = c.prepare(&format!(
            "select sid, name, profile, role, cwd, task, job, acp, parent, at, life, since, turn, holds, queue, \
             relaunches, rev, meta from asession {filter} order by at, sid"
        ))?;
        let rows = q.query_map([], |r| {
            let rec: super::Row = (
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                r.get(5)?,
                r.get(6)?,
                r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                r.get(8)?,
                r.get::<_, Option<f64>>(9)?.unwrap_or_default(),
            );
            let cols: Cols = (
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
                r.get(15)?,
                r.get(16)?,
            );
            let meta: Option<String> = r.get(17)?;
            Ok((rec, cols, meta))
        })?;
        rows.map(|r| {
            let (rec, cols, meta) = r?;
            Ok(Listed {
                rec,
                row: row_of(cols),
                meta: meta
                    .and_then(|m| serde_json::from_str(&m).ok())
                    .unwrap_or(Value::Null),
            })
        })
        .collect()
    })
    .await
}

/// SID's `meta` key KEY set to VALUE (false: no such row).
pub async fn set_meta_key(
    db: &urdr::Handle,
    sid: &str,
    key: &'static str,
    value: Value,
) -> Result<bool, urdr::Error> {
    let (sid, path, value) = (sid.to_owned(), format!("$.{key}"), value.to_string());
    db.write(move |c| {
        Ok(c.execute(
            "update asession set meta = json_set(coalesce(meta, '{}'), ?2, json(?3)) where sid = ?1",
            (sid, path, value),
        )? == 1)
    })
    .await
}

/// The session that REQUEST started, if one did: its id and name.
pub async fn by_start_request(
    db: &urdr::Handle,
    request: &str,
) -> Result<Option<(String, String)>, urdr::Error> {
    let request = request.to_owned();
    db.read(move |c| {
        let mut q = c.prepare(
            "select sid, name from asession where json_extract(meta, '$.start_request') = ?1",
        )?;
        let mut rows = q.query_map([request], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.next().transpose()?)
    })
    .await
}

/// A session of drgnx, as far as it stands for a conversation of a program.
pub struct Own {
    /// The id that the program of the session gave its conversation.
    pub acp: String,
    /// The copy that it goes on in, when it went on from a terminal.
    pub copy: Option<String>,
    /// What was copied: the conversation as `WORD:ID` and the bytes of it.
    pub from: Option<(String, u64)>,
}

pub async fn own_ids(db: &urdr::Handle) -> Result<Vec<Own>, urdr::Error> {
    db.read(|c| {
        let mut q = c.prepare(
            "select acp, json_extract(meta, '$.copy'),
                    json_extract(meta, '$.from.program') || ':' || json_extract(meta, '$.from.id'),
                    json_extract(meta, '$.from.mark')
             from asession where acp is not null",
        )?;
        let ids = q.query_map([], |r| {
            let from: Option<String> = r.get(2)?;
            let mark: Option<i64> = r.get(3)?;
            Ok(Own {
                acp: r.get(0)?,
                copy: r.get(1)?,
                from: from.zip(mark).map(|(f, m)| (f, m as u64)),
            })
        })?;
        Ok(ids.collect::<Result<_, _>>()?)
    })
    .await
}

/// The sessions that hold the text of a conversation of a terminal: one that went on in a copy of it (`copy`), and a fork
/// of such a session (`saved`).
pub async fn saved_ids(db: &urdr::Handle) -> Result<Vec<String>, urdr::Error> {
    db.read(|c| {
        let mut q = c.prepare(
            "select sid from asession where json_extract(meta, '$.copy') is not null \
             or json_extract(meta, '$.saved') is not null",
        )?;
        let ids = q.query_map([], |r| r.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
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
