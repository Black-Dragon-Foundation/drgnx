//! `work.db`'s schema: one, made whole (docs/develop/store.md). No migrations before launch: a file of another schema
//! is deleted before it is opened ([`open_rule`], through `urdr::reset_unless_schema`, the one decision for every store)
//! and made again here, with a new `instance` (data-flow design §8.5) and a `reset` note saying what it was. The
//! records are imported again from the org folder's docs.
//!
//! The tables: the graph's (`urdr::graph::schema::GRAPH_DDL`), the coordination tables (`agent`, `card`, `event`, `job`,
//! `message`, `review_mark`, `spend`, each with the `tx` that wrote the row), `parsed_file` and `kv` behind the
//! read-only views `file` and `meta`, the agent timeline (`step`, `step_detail`, `worktree_base`), the forecasts, the
//! record mirrors, and the views `node`, `edge`, `jtask`, `jdep` and `decision` over the graph.

use std::path::Path;
use std::sync::Arc;

use urdr::Connection;
use urdr::graph::schema::{GRAPH_DDL, SENTINEL};
use urdr::graph::{OpenOutcome, OpenRule};

/// The schema this module makes: the wire's number (`runstav::registry::SCHEMA`, above every number the migrations it
/// replaced went to, 7 to 19, so a file they made is of another schema and is deleted).
pub const SCHEMA: u32 = runstav::registry::SCHEMA;

/// The read views' level (`kv` `compat-read`).
pub const COMPAT_READ: u32 = 6;

/// `step_detail.origin`: how the hub learned what a step read, searched or fetched.
pub const ORIGINS: [&str; 5] = ["acp", "acp-title", "browser", "command", "opened"];

/// The store's file name, in the hub's data directory.
pub const FILE: &str = "work.db";

const BUSY_TEXT: &str =
    "work.db is busy (another process writes it); it is opened again at the next tick";
const CHANGED_TEXT: &str = "work.db changed while it was made; it is read again at the next tick";

/// The coordination tables, `parsed_file` and `kv`, the timeline, the forecasts and the record mirrors.
const TABLES: &str = r#"
create table agent (id text primary key, kind text, name text, cwd text, worktree text, branch text,
  base text, plan text, task text, pid integer, started real, seen real, tx integer);
create table card (id integer primary key, job text, task text, kind text, title text,
  data text check (data is null or json_valid(data)), state text, at real, settled_at real, choice text, ref integer,
  tx integer, entity integer);
create index card_job on card(job, state);
create table event (id integer primary key autoincrement, at real, agent text, job text, task text, kind text,
  summary text, data text check (data is null or json_valid(data)), turn integer, tx integer);
create index event_agent on event(agent, id);
create index event_at on event(at);
create index event_job on event(job, id);
create index event_kind on event(kind, id);
create table job (id text primary key, title text, plan text, repo text, status text, created real,
  data text check (data is null or json_valid(data)), tx integer);
create table message (id integer primary key, job text, sender text, recipient text, text text,
  state text, reason text, at real, delivered real, read real, acted real, answers integer, tx integer,
  entity integer);
create index message_to on message(recipient, state);
create table review_mark (agent text, path text, state text, hash text, at real, tx integer,
  primary key (agent, path));
create table spend (at real, job text, task text, agent text, provider text, model text,
  input integer, output integer, cost real, status integer, tx integer);
create index spend_job on spend(job);
create table parsed_file (path text primary key, mtime real);
create table kv (key text primary key, value text);
create view file as select path, mtime from parsed_file;
create view meta as select key, value from kv;

create table step (
  id integer primary key,
  session text not null,
  task text, plan text, project text,
  agent text, provider text,
  seq integer not null,
  class text not null,
  start real not null,
  end real,
  tool text, tool_kind text,
  message_id text, turn_id text,
  snapshot text,
  log_version integer,
  tokens_in integer not null default 0, tokens_out integer not null default 0,
  cache_read integer not null default 0, cache_write integer not null default 0,
  cost real, cost_unit text,
  context integer,
  acp text, head text, history_op integer, undone_by integer,
  machine text, slots_used integer, slots_total integer);
create unique index step_session on step(session, seq);
create index step_task on step(task) where task is not null;
create index step_plan on step(plan) where plan is not null;
create index step_project on step(project) where project is not null;
create index step_session_start on step(session, start);
create table step_detail (
  step integer primary key references step(id),
  tool text, kind text, path text, line_start integer, line_end integer,
  query text, url text, title text,
  parent_tool text,
  origin text not null check (origin in ('acp', 'acp-title', 'browser', 'command', 'opened')));
create table worktree_base (
  worktree text primary key,
  repo text not null,
  base_branch text, base_commit text, base_tree text,
  at real not null);

create table forecast_sample(
  task text primary key, job text not null, project text, role text not null,
  profile text, provider text, model text, brief_bytes integer not null, tasks integer not null default 1,
  tokens_in integer not null, tokens_out integer not null, cache_read integer not null, cache_write integer not null,
  turns integer not null, active_secs real not null, wall_secs real not null, job_wait_secs real not null,
  wakes integer not null, cold_wakes integer not null, context integer,
  cost real, cost_unit text, outcome text not null, last_step integer not null, at real not null);
create index forecast_sample_class on forecast_sample(role, profile);
create table forecast_made(
  job text not null, task text not null, made_at real not null, role text, profile text, model text,
  tokens_p50 real not null, tokens_p90 real not null, secs_p50 real not null, secs_p90 real not null,
  cost_p50 real, cost_p90 real, cost_unit text, basis text not null, n integer not null,
  start_p50 real, start_p90 real, finish_p50 real, finish_p90 real,
  primary key (job, task));
create index entity_manager_job on entity(json_extract(data, '$.job'))
  where json_extract(data, '$.role') = 'manager' and retired_tx is null;

create table mirror (
  path text primary key,
  head text not null,
  kind text not null,
  root text,
  state text not null,
  data text not null,
  at real not null default 0
);
create table mirror_edit (
  id integer primary key,
  path text not null,
  author text not null,
  text text not null,
  digest text not null,
  kind text not null,
  at real not null default 0
);
create index mirror_edit_path on mirror_edit (path, id);
create table mirror_claim (
  id integer primary key,
  agent text not null,
  path text not null,
  digest text,
  at real not null default 0
);
create index mirror_claim_path on mirror_claim (path, id);
create table held_copy (
  path text primary key,
  at real not null default 0
);
"#;

/// Schema 6's five tables as views over the graph's current, non-retired rows, with their exact columns in order.
fn views() -> String {
    format!(
        "
create view node as
select e.id as id, e.kind as kind, e.title as title,
  json_extract(e.data, '$.path') as path,
  json_extract(e.data, '$.line') as line,
  e.status as status,
  coalesce(json_extract(e.data, '$.parent'),
           (select p.id from link l join entity p on p.n = l.src
            where l.dst = e.n and l.kind = 'parent_of' and l.tx_to = {SENTINEL}
              and p.retired_tx is null order by l.id limit 1)) as parent,
  json_extract(e.data, '$.ord') as ord,
  e.source as source,
  nullif(json_remove(e.data, '$.path', '$.line', '$.parent', '$.ord'), '{{}}') as data,
  (select t.at from tx t where t.id = e.updated_tx) as updated
from entity e
where e.retired_tx is null
  and (e.kind in ('spec', 'plan', 'step', 'todo', 'ruling', 'commit', 'branch')
       or (e.kind = 'task' and json_extract(e.data, '$.job') is null));

create view edge as
select case when s.kind = 'file' then substr(s.id, 6) else s.id end as src,
  case when d.kind = 'file' then substr(d.id, 6) else d.id end as dst,
  coalesce(json_extract(l.data, '$.was'), case l.kind when 'on_branch' then 'on-branch' else l.kind end) as kind,
  l.origin as origin,
  l.source as source
from link l join entity s on s.n = l.src join entity d on d.n = l.dst
where l.tx_to = {SENTINEL} and s.retired_tx is null and d.retired_tx is null
  and (l.kind in ('derives', 'implements', 'on_branch') or json_extract(l.data, '$.was') is not null);

create view jtask as
select substr(e.id, 6) as id,
  json_extract(e.data, '$.job') as job,
  json_extract(e.data, '$.n') as n,
  e.title as title,
  json_extract(e.data, '$.role') as role,
  e.status as status,
  e.assignee as agent,
  e.lease_until as lease_until,
  nullif(json_remove(e.data, '$.job', '$.n', '$.role'), '{{}}') as data
from entity e
where e.retired_tx is null and e.kind = 'task' and substr(e.id, 1, 6) <> 'task:/'
  and json_extract(e.data, '$.job') is not null;

create view jdep as
select substr(t.id, 6) as task, substr(d.id, 6) as dep
from link l join entity d on d.n = l.src join entity t on t.n = l.dst
where l.kind = 'blocks' and l.tx_to = {SENTINEL} and d.retired_tx is null and t.retired_tx is null
  and json_extract(t.data, '$.job') is not null and json_extract(d.data, '$.job') is not null;

create view decision as
select json_extract(e.data, '$.n') as n,
  json_extract(e.data, '$.kind') as kind,
  e.title as subject,
  json_extract(e.data, '$.task') as task,
  json_extract(e.data, '$.paths') as paths,
  e.body as reason,
  json_extract(e.data, '$.author') as author,
  e.status as status,
  coalesce((select json_extract(o.data, '$.n') from link l join entity o on o.n = l.dst
            where l.src = e.n and l.kind = 'supersedes' and l.tx_to = {SENTINEL}),
           json_extract(e.data, '$.replaces')) as replaces,
  json_extract(e.data, '$.at') as at,
  json_extract(e.data, '$.ver') as ver,
  json_extract(e.data, '$.job') as job,
  json_extract(e.data, '$.sources') as sources
from entity e
where e.retired_tx is null and e.kind = 'decision';
"
    )
}

/// The writer's opening rule for the file at PATH. A file of another schema is deleted now (before the writer opens
/// it); the rule then makes the schema on an empty file, with the new `instance` and, after a reset, the `reset` note;
/// a file of this schema is ready as it is.
pub fn open_rule(path: &Path) -> OpenRule {
    let reset = urdr::reset_unless_schema(path, SCHEMA, "kv").map_err(|e| e.to_string());
    Arc::new(move |conn: &mut Connection, _path: &Path| match &reset {
        Err(e) => OpenOutcome::Failed(format!(
            "work.db: cannot reset a file of another schema: {e}"
        )),
        Ok(found) => open(conn, *found),
    })
}

fn open(conn: &mut Connection, reset: Option<u32>) -> OpenOutcome {
    let tables: i64 = match conn.query_row("select count(*) from sqlite_master", [], |r| r.get(0)) {
        Ok(n) => n,
        Err(e) => return OpenOutcome::NotReady(format!("work.db cannot be read: {e}")),
    };
    if tables == 0 {
        return match make(conn, reset) {
            Ok(()) => OpenOutcome::Ready { schema: SCHEMA },
            Err(Stop::Busy(t)) => OpenOutcome::NotReady(t),
            Err(Stop::Failed(r)) => {
                OpenOutcome::Failed(format!("work.db: cannot make the schema: {r}"))
            }
        };
    }
    match schema_of(conn) {
        Err(e) => OpenOutcome::NotReady(format!("work.db cannot be read: {e}")),
        Ok(SCHEMA) => OpenOutcome::Ready { schema: SCHEMA },
        // only a file made between the reset and this open (another process, another version)
        Ok(s) => OpenOutcome::NotReady(format!(
            "work.db is schema {s}, not {SCHEMA}: it is deleted and made again when the hub starts"
        )),
    }
}

/// Why making the schema stopped.
enum Stop {
    /// Another process held the write lock, or changed the file meanwhile: nothing done; tried again at the next tick.
    Busy(String),
    Failed(String),
}

impl From<urdr::SqliteError> for Stop {
    fn from(e: urdr::SqliteError) -> Stop {
        let e = urdr::Error::Sqlite(e);
        if urdr::is_busy(&e) {
            Stop::Busy(BUSY_TEXT.into())
        } else {
            Stop::Failed(e.to_string())
        }
    }
}

/// `kv.schema` as a number; 0 without one.
fn schema_of(conn: &Connection) -> Result<u32, String> {
    let v: Option<String> =
        match conn.query_row("select value from kv where key = 'schema'", [], |r| {
            r.get(0)
        }) {
            Ok(v) => Some(v),
            Err(urdr::SqliteError::QueryReturnedNoRows) => None,
            Err(e) => return Err(e.to_string()),
        };
    Ok(v.and_then(|s| s.trim().parse().ok()).unwrap_or(0))
}

/// The schema on an empty file, in one transaction: the tables, the views, `kv`'s `schema`, `compat-read`, `instance`
/// and (after a reset) `reset`.
fn make(conn: &mut Connection, reset: Option<u32>) -> Result<(), Stop> {
    conn.execute_batch("begin immediate")?;
    let out = (|| {
        let tables: i64 = conn.query_row("select count(*) from sqlite_master", [], |r| r.get(0))?;
        if tables != 0 {
            return Err(Stop::Busy(CHANGED_TEXT.into()));
        }
        conn.execute_batch(GRAPH_DDL)?;
        conn.execute_batch(TABLES)?;
        conn.execute_batch(&views())?;
        let put = |key: &str, value: String| {
            conn.execute("insert into kv (key, value) values (?1, ?2)", (key, value))
        };
        put("schema", SCHEMA.to_string())?;
        put("compat-read", COMPAT_READ.to_string())?;
        put("instance", urdr::new_instance())?;
        if let Some(found) = reset {
            put("reset", format!("schema {found} to {SCHEMA}"))?;
        }
        Ok(())
    })();
    match out {
        Ok(()) => conn.execute_batch("commit").map_err(|e| {
            crate::rollback(conn);
            e.into()
        }),
        Err(e) => {
            crate::rollback(conn);
            Err(e)
        }
    }
}

/// A file at PATH made whole as the opening of a missing file makes it (no writer started): for tests that put a
/// `work.db` in place before the hub or a store opens it.
pub fn make_file(path: &Path) -> villa::Result<()> {
    // a name already taken is fine: the file is made whole below either way
    eitri::create_new(path, 0o600).map_err(|e| villa::Error::io(e.to_string()))?;
    let mut conn = urdr::open_scratch(path).map_err(|e| villa::Error::io(e.to_string()))?;
    make(&mut conn, None).map_err(|s| match s {
        Stop::Busy(t) => villa::Error::unavailable(t),
        Stop::Failed(t) => villa::Error::internal(t),
    })
}

/// A fresh database on CONN (an empty one), as the opening of a missing file leaves it: the writers' unit tests run on it.
#[cfg(test)]
pub(crate) fn make_fresh(conn: &mut Connection) -> Result<(), String> {
    make(conn, None).map_err(|s| match s {
        Stop::Busy(t) | Stop::Failed(t) => t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every table, index and view with its columns (the FTS shadow tables apart).
    fn shape(c: &Connection) -> Vec<String> {
        let mut q = c
            .prepare(
                "select m.type || ' ' || m.name || ' ' ||
                   coalesce((select group_concat(i.name || ':' || i.type, ',') from pragma_table_info(m.name) i), '')
                 from sqlite_master m
                 where m.name not like 'sqlite_%' and m.name not like 'entity_fts%' order by 1",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `test/fixtures/work-db.sql` is what a file put in place before the hub starts runs: it is the schema.
    #[test]
    fn the_fixture_is_the_schema() {
        let mut made = Connection::open_in_memory().unwrap();
        assert!(make(&mut made, None).is_ok(), "the schema is made");
        let fixture = Connection::open_in_memory().unwrap();
        fixture
            .execute_batch(include_str!("../../../../test/fixtures/work-db.sql"))
            .unwrap();
        assert_eq!(shape(&fixture), shape(&made));
        assert_eq!(
            urdr::meta(&fixture, "schema").unwrap(),
            Some(SCHEMA.to_string())
        );
    }

    /// No migrations before launch: a file of another schema, older or newer, is deleted and made again, with a new
    /// `instance` and the `reset` note; a file of this schema is kept.
    #[test]
    fn a_file_of_another_schema_is_made_again_and_one_of_this_schema_is_kept() {
        for found in [19_u32, 99] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(&file).unwrap();
            let c = Connection::open(&file).unwrap();
            c.execute("update kv set value = ?1 where key = 'schema'", [found])
                .unwrap();
            c.execute("insert into event (at, kind) values (1.0, 'old')", [])
                .unwrap();
            let old = urdr::meta(&c, "instance").unwrap().unwrap();
            drop(c);
            let rule = open_rule(&file);
            let mut conn = Connection::open(&file).unwrap();
            assert_eq!(
                rule(&mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            assert_eq!(
                urdr::meta(&conn, "reset").unwrap(),
                Some(format!("schema {found} to {SCHEMA}"))
            );
            assert_ne!(urdr::meta(&conn, "instance").unwrap().unwrap(), old);
            let n: i64 = conn
                .query_row("select count(*) from event", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "the old rows are gone");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        make_file(&file).unwrap();
        let before = urdr::meta(&Connection::open(&file).unwrap(), "instance").unwrap();
        let rule = open_rule(&file);
        let mut conn = Connection::open(&file).unwrap();
        assert_eq!(
            rule(&mut conn, &file),
            OpenOutcome::Ready { schema: SCHEMA }
        );
        assert_eq!(urdr::meta(&conn, "instance").unwrap(), before);
        assert_eq!(urdr::meta(&conn, "reset").unwrap(), None);
    }
}
