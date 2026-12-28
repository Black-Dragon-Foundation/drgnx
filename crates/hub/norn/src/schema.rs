//! `work.db`'s schema chain (docs/develop/store.md), run by `urdr::schema` ([`open_rule`]): made whole, kept, moved
//! forward after a backup, or refused. work.db is a source store: at hub start a file that a rebuild would empty is
//! refused (`ratatoskr store reset work.db`), never rebuilt. A rebuilt file has a new `instance` (data-flow design
//! §8.5) and a `rebuilt` note saying what it was; its records are imported again from the org folder's docs.
//!
//! The tables: the graph's (`urdr::graph::schema::GRAPH_DDL`), the coordination tables (`agent`, `card`, `event`, `job`,
//! `message`, `review_mark`, `spend`, each with the `tx` that wrote the row), `parsed_file` behind the read-only view
//! `file`, the `meta` table (the file's number and keys), the agent timeline (`step`, `step_detail`, `worktree_base`), the forecasts, the
//! record mirrors, and the views `node`, `edge`, `jtask`, `jdep` and `decision` over the graph.

use std::path::Path;
use std::sync::Arc;

use urdr::Connection;
use urdr::graph::schema::{GRAPH_DDL, SENTINEL};
use urdr::graph::{OpenOutcome, OpenRule};

/// The schema this module makes: the wire's number (`runstav::registry::SCHEMA`, above every number the migrations it
/// replaced went to, 7 to 19, so a file they made is of another schema and is deleted).
pub const SCHEMA: u32 = runstav::registry::SCHEMA;

/// The read views' level (`meta` `compat-read`).
pub const COMPAT_READ: u32 = 6;

/// `step_detail.origin`: how the hub learned what a step read, searched or fetched.
pub const ORIGINS: [&str; 5] = ["acp", "acp-title", "browser", "command", "opened"];

/// The store's file name, in the hub's data directory.
pub const FILE: &str = "work.db";

const BUSY_TEXT: &str =
    "work.db is busy (another process writes it); it is opened again at the next tick";
const CHANGED_TEXT: &str = "work.db changed while it was made; it is read again at the next tick";

/// The coordination tables, `parsed_file`, the timeline, the forecasts and the record mirrors.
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
create view file as select path, mtime from parsed_file;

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

/// 20 to 21 (hub supervisor design, S4): the spend of the days past `retention.spend-days`, one row for each day, job, task,
/// agent, provider and model, written only by the retention (`write::spend::roll_up`). `requests` is the count of requests
/// the row stands for; every reader of the budgets adds this table to `spend` (`read::spend`).
const SPEND_DAY: &str = "
create table spend_day (day integer not null, job text, task text, agent text, provider text, model text,
  input integer not null, output integer not null, cost real not null, requests integer not null, tx integer);
create index spend_day_job on spend_day(job);
";

/// The view `edge`: the links of the three kinds schema 6 had as a table, current and between live entities. The number
/// is [`SENTINEL`] (a test holds it to that).
const EDGE_VIEW: &str = "create view edge as
select case when s.kind = 'file' then substr(s.id, 6) else s.id end as src,
  case when d.kind = 'file' then substr(d.id, 6) else d.id end as dst,
  case l.kind when 'on_branch' then 'on-branch' else l.kind end as kind,
  l.origin as origin,
  l.source as source
from link l join entity s on s.n = l.src join entity d on d.n = l.dst
where l.tx_to = 4611686018427387904 and s.retired_tx is null and d.retired_tx is null
  and l.kind in ('derives', 'implements', 'on_branch');";

/// 23 to 24 (the allocator, 2026-12-20: a runner's `profile` became its `role`): each runner record gets the role of its
/// profile (`workstation` is `shared`, `dedicated` stays) in place of the profile. Without it a new hub cannot read the
/// record, and the runner is gone from its list. The write is the graph's ([`urdr::graph::schema::RUNNER_ROLE_STEP`]).
const RUNNER_ROLE: &str = urdr::graph::schema::RUNNER_ROLE_STEP;

/// 24 to 25: the hub's own entities are told apart from the unplaced, and the unplaced are placed
/// ([`crate::backfill`]): placing asks git and writes through the graph, so the step only leaves the mark. And the
/// records keep each fact once ([`urdr::graph::schema::SCHEMA_25_STEP`]).
const SCHEMA_25: &str = urdr::graph::schema::SCHEMA_25_STEP;

/// 21 to 22 (no migration-era data is left to keep): the `imported` flag of `tx` (txs synthesized at a migration) goes,
/// and so does the `ledger-of` kept as `relates` with `data.was`, which the view `edge` read.
const DROP_IMPORTED: &str = "
alter table tx drop column imported;
drop view edge;
create view edge as
select case when s.kind = 'file' then substr(s.id, 6) else s.id end as src,
  case when d.kind = 'file' then substr(d.id, 6) else d.id end as dst,
  case l.kind when 'on_branch' then 'on-branch' else l.kind end as kind,
  l.origin as origin,
  l.source as source
from link l join entity s on s.n = l.src join entity d on d.n = l.dst
where l.tx_to = 4611686018427387904 and s.retired_tx is null and d.retired_tx is null
  and l.kind in ('derives', 'implements', 'on_branch');
";

/// 22 to 23 (the store standard, decision 8): the number and the keys of the file are the rows of the `meta` table, as in
/// every other store file. The table `kv` that `meta` was a read-only view over is `meta` now, and `kv` is gone. (The
/// manager writes `schema` and `applied` after the steps, so it finds the table.)
const META_TABLE_FROM_KV: &str = "
drop view meta;
create table meta(key text primary key, value text not null);
insert into meta(key, value) select key, value from kv where value is not null;
drop table kv;
";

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

{EDGE_VIEW}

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

/// work.db's `create`: the graph's tables, the coordination tables and the views, then the read level (`compat-read`).
/// The manager makes `meta` first and adds `schema`, `instance`, `applied` and (after a rebuild) `rebuilt` to it.
fn create() -> String {
    format!(
        "{GRAPH_DDL}\n{TABLES}\n{SPEND_DAY}\n{}\ninsert into meta (key, value) values ('compat-read', '{COMPAT_READ}');",
        views()
    )
}

/// work.db's schema chain: a source store (the records, notes, reports, steps and spend), the number in `meta.schema`.
/// At hub start a file that a rebuild would empty is refused, never rebuilt (`ratatoskr store reset work.db`); a
/// rebuilt file takes its records again from the org folder's docs.
pub static CHAIN: urdr::Schema = urdr::Schema {
    file: "work.db",
    place: urdr::schema::Place::One(urdr::schema::Root::Data, "work.db"),
    class: urdr::schema::Class::Source,
    base: 20,
    create,
    steps: &[
        urdr::schema::Step {
            to: 21,
            up: urdr::schema::Up::Sql(SPEND_DAY),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 22,
            up: urdr::schema::Up::Sql(DROP_IMPORTED),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 23,
            up: urdr::schema::Up::Sql(META_TABLE_FROM_KV),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 24,
            up: urdr::schema::Up::Sql(RUNNER_ROLE),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 25,
            up: urdr::schema::Up::Sql(SCHEMA_25),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::Records,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&CHAIN));

/// The text a refused work.db gives (the writer's `NotReady` text, and `doctor`'s): what was found and the fix.
fn refused_text(found: u32, why: &urdr::schema::RefuseWhy) -> String {
    if let urdr::schema::RefuseWhy::Missing(path) = why {
        return format!(
            "work.db is missing or empty ({}); it must be there, so it is not made again. Put the file back. When the \
             last update changed this store, `drgnx update --back` serves its older copy",
            path.display()
        );
    }
    if matches!(why, urdr::schema::RefuseWhy::NeedsUpdate) {
        return format!(
            "work.db has schema {found} and this program reads {SCHEMA}; only `drgnx update` changes it (`drgnx store \
             apply` when this version is installed already), so it is left as it is"
        );
    }
    format!(
        "work.db is refused (found schema {found}, this binary makes {SCHEMA}: {why:?}); it does not serve. \
         `drgnx update --back` goes back to the version before; `drgnx store reset work.db` backs it up and makes it \
         again"
    )
}

/// The writer's opening rule for the file at PATH. The schema manager opens the file now (before the writer does): it
/// makes it, keeps it, moves it forward after a backup, or refuses it. The rule then answers for what the writer's own
/// connection finds: a file of this schema is ready; an empty one (a file put in place while the hub runs) is made.
pub fn open_rule(b: &saman::Blocking, path: &Path) -> OpenRule {
    open_rule_with(b, path, &urdr::schema::install(path))
}

/// [`open_rule`] for a `work.db` that MUST_EXIST: a missing or empty file is refused, now and at each open again (the
/// writer of the file takes the same `WriterOpts::must_exist`).
pub fn open_rule_of(b: &saman::Blocking, path: &Path, must_exist: bool) -> OpenRule {
    rule_of(b, path, &urdr::schema::install(path), must_exist)
}

/// [`open_rule`] under INSTALL (who opens the file, and where the snapshots go): `ratatoskr update` and the tests that
/// rebuild a source store.
pub fn open_rule_with(
    b: &saman::Blocking,
    path: &Path,
    install: &urdr::schema::Install,
) -> OpenRule {
    rule_of(b, path, install, false)
}

fn rule_of(
    b: &saman::Blocking,
    path: &Path,
    install: &urdr::schema::Install,
    must_exist: bool,
) -> OpenRule {
    // run now (the refusal is known before the writer opens the file); a file that cannot be opened yet (its folder is
    // not there) is tried again at the next call of the rule
    let first = manage(b, path, install, must_exist);
    let opened: Arc<std::sync::Mutex<Option<urdr::schema::Opened>>> =
        Arc::new(std::sync::Mutex::new(first.ok().filter(|o| !missing(o))));
    let (path, install) = (path.to_path_buf(), install.clone());
    let managing = saman::Serial::new();
    Arc::new(
        move |b: &saman::Blocking, conn: &mut Connection, _path: &Path| {
            let turn = managing.enter(b);
            // the schema manager's open is one step at a time (`managing`); `opened` is locked to look and to set it
            let pending = saman::lock(&opened).is_none();
            if pending {
                match manage(b, &path, &install, must_exist) {
                    // looked at again at the next call: the file may be put back
                    Ok(urdr::schema::Opened::Refused { found, why })
                        if matches!(why, urdr::schema::RefuseWhy::Missing(_)) =>
                    {
                        return OpenOutcome::NotReady(refused_text(found, &why));
                    }
                    Ok(o) => *saman::lock(&opened) = Some(o),
                    Err(e) => {
                        return OpenOutcome::NotReady(format!(
                            "work.db: cannot open the schema yet: {e}"
                        ));
                    }
                }
            }
            drop(turn);
            let refused = match saman::lock(&opened).as_ref() {
                Some(urdr::schema::Opened::Refused { found, why }) => {
                    Some(refused_text(*found, why))
                }
                _ => None,
            };
            match refused {
                Some(text) => OpenOutcome::NotReady(text),
                None => open(b, conn, must_exist),
            }
        },
    )
}

/// Whether OPENED is the refusal of a file that must be there and is not.
fn missing(opened: &urdr::schema::Opened) -> bool {
    matches!(
        opened,
        urdr::schema::Opened::Refused {
            why: urdr::schema::RefuseWhy::Missing(_),
            ..
        }
    )
}

/// The schema manager's opening of the file at PATH, its connection closed again.
fn manage(
    b: &saman::Blocking,
    path: &Path,
    install: &urdr::schema::Install,
    must_exist: bool,
) -> Result<urdr::schema::Opened, String> {
    let cfg = urdr::schema::Cfg {
        file_mode: 0o600,
        must_exist,
        ..urdr::schema::Cfg::default()
    };
    urdr::schema::open_with(b, &CHAIN, path, install, cfg)
        .map(|(conn, opened)| {
            drop(conn);
            opened
        })
        .map_err(|e| e.to_string())
}

fn open(b: &saman::Blocking, conn: &mut Connection, must_exist: bool) -> OpenOutcome {
    let tables: i64 = match conn.query_row("select count(*) from sqlite_master", [], |r| r.get(0)) {
        Ok(n) => n,
        Err(e) => return OpenOutcome::NotReady(format!("work.db cannot be read: {e}")),
    };
    if tables == 0 && must_exist {
        return OpenOutcome::NotReady(
            "work.db is empty: it must be there, so it is not made again".into(),
        );
    }
    if tables == 0 {
        return match make(conn) {
            Ok(()) => OpenOutcome::Ready { schema: SCHEMA },
            Err(Stop::Busy(t)) => OpenOutcome::NotReady(t),
            Err(Stop::Failed(r)) => {
                OpenOutcome::Failed(format!("work.db: cannot make the schema: {r}"))
            }
        };
    }
    match schema_of(conn) {
        Err(e) => OpenOutcome::NotReady(format!("work.db cannot be read: {e}")),
        Ok(SCHEMA) => match crate::backfill::run(b, conn) {
            Ok(()) => OpenOutcome::Ready { schema: SCHEMA },
            Err(e) => OpenOutcome::NotReady(e.to_string()),
        },
        // only a file put in place after the manager opened the path (another process, another version)
        Ok(s) => OpenOutcome::NotReady(format!(
            "work.db is schema {s}, not {SCHEMA}: it is refused at the next start (`drgnx store reset work.db`)"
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

/// `meta.schema` as a number; 0 without one.
fn schema_of(conn: &Connection) -> Result<u32, String> {
    let v: Option<String> =
        match conn.query_row("select value from meta where key = 'schema'", [], |r| {
            r.get(0)
        }) {
            Ok(v) => Some(v),
            Err(urdr::SqliteError::QueryReturnedNoRows) => None,
            Err(e) => return Err(e.to_string()),
        };
    Ok(v.and_then(|s| s.trim().parse().ok()).unwrap_or(0))
}

/// The schema on an empty database, in one transaction, by the schema manager (`urdr::schema::make_on`): the tables,
/// the views, `meta`'s `schema`, `compat-read`, `instance`.
fn make(conn: &mut Connection) -> Result<(), Stop> {
    urdr::schema::make_on(conn, &CHAIN).map_err(|e| match e {
        // not empty any more: another process made it first
        urdr::Error::Refused(_) => Stop::Busy(CHANGED_TEXT.into()),
        urdr::Error::Sqlite(e) => e.into(),
        e => Stop::Failed(e.to_string()),
    })
}

/// A file at PATH made whole as the opening of a missing file makes it (no writer started): for tests that put a
/// `work.db` in place before the hub or a store opens it. A test build of this crate, or a `test-hooks` build, has it:
/// the product opens the file through the schema manager.
#[cfg(any(test, feature = "test-hooks"))]
pub fn make_file(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    // a name already taken is fine: the file is made whole below either way
    eitri::create_new(b, path, 0o600).map_err(|e| villa::Error::io(e.to_string()))?;
    let mut conn = urdr::open_scratch(path).map_err(|e| villa::Error::io(e.to_string()))?;
    make(&mut conn).map_err(|s| match s {
        Stop::Busy(t) => villa::Error::unavailable(t),
        Stop::Failed(t) => villa::Error::internal(t),
    })
}

/// A fresh database on CONN (an empty one), as the opening of a missing file leaves it: the writers' unit tests run on it.
#[cfg(test)]
pub(crate) fn make_fresh(conn: &mut Connection) -> Result<(), String> {
    make(conn).map_err(|s| match s {
        Stop::Busy(t) | Stop::Failed(t) => t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use urdr::graph::entity::Home;

    /// The keys of a fresh file as schema 22 kept them: a table `kv`, and `meta` a read-only view over it. A test puts a
    /// fresh file back in the shape of an older schema with this and the older shape's other changes. No file before 25
    /// has `entity.hub` or the passed tests' tables.
    const KEYS_IN_KV: &str =
        "alter table entity drop column hub; drop table run_test; drop table test_name;
         create table kv (key text primary key, value text);
         insert into kv (key, value) select key, value from meta;
         drop table meta;
         create view meta as select key, value from kv;";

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
        let mut made = urdr::open_memory().unwrap();
        assert!(make(&mut made).is_ok(), "the schema is made");
        let fixture = urdr::open_memory().unwrap();
        fixture
            .execute_batch(include_str!("../../../../test/fixtures/work-db.sql"))
            .unwrap();
        assert_eq!(shape(&fixture), shape(&made));
        assert_eq!(
            urdr::meta(&fixture, "schema").unwrap(),
            Some(SCHEMA.to_string())
        );
    }

    /// 24 to 25: an entity without a project takes the one of the repository of its file, of its worktree (a removed
    /// worktree: its checkout), or of its session; what no fact places stays without and is counted.
    #[test]
    fn a_file_of_schema_24_places_its_records_by_their_own_facts() {
        urdr::schema::testing::as_the_update();
        use crate::project::tests::repo;
        use crate::scope::testkit::{user, write};
        use urdr::graph::entity::{self, EntityNew, Origin};

        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let base = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let org = repo(b, &base, "org", Some(1_700_000_000));
            eitri::fs::create_dir_all(b, org.join("docs")).unwrap();
            let plain = base.join("plain");
            eitri::fs::create_dir_all(b, &plain).unwrap();
            let file = base.join("work.db");
            make_file(b, &file).unwrap();
            let mut c = urdr::open_fixture(&file).unwrap();
            let root = crate::project::resolve(b, &org).unwrap().unwrap();
            let known = write(&mut c, user(), |tx| crate::project::register(tx, &root)).unwrap();
            let mut put =
                |id: &str, kind: &str, data: serde_json::Value, session: Option<&str>, project| {
                    // a run is the hub's to write
                    let mut meta =
                        urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test");
                    meta.session = session.map(Into::into);
                    meta.project = project;
                    write(&mut c, meta, |tx| {
                        entity::create(
                            tx,
                            EntityNew {
                                id: id.into(),
                                kind: kind.into(),
                                home: Home::found(None, "a fixture"),
                                title: Some(id.into()),
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data,
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )
                    })
                    .unwrap();
                };
            let of_file = |f: std::path::PathBuf| serde_json::json!({"records": {"file": f}});
            let none = serde_json::json!({});
            put(
                "plan:file",
                "plan",
                of_file(org.join("docs/p.md")),
                None,
                None,
            );
            put(
                "run:gone-worktree",
                "run",
                serde_json::json!({"worktree": org.join(".claude/worktrees/gone")}),
                None,
                None,
            );
            put(
                "note:session",
                "note",
                none.clone(),
                Some("s1"),
                Some(known),
            );
            put(
                "memory:session",
                "memory",
                none.clone(),
                Some("s1"),
                Some(known),
            );
            put("note:nothing", "note", none.clone(), None, None);
            put(
                "plan:no-repository",
                "plan",
                of_file(plain.join("p.md")),
                None,
                None,
            );
            c.execute_batch(
                "alter table entity drop column hub; drop table run_test; drop table test_name; \
                 update meta set value = '24' where key = 'schema';",
            )
            .unwrap();
            drop(c);
            let rule = open_rule(b, &file);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            let project_of = |id: &str| -> Option<i64> {
                conn.query_row("select project from entity where id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap()
            };
            assert_eq!(project_of("plan:file"), Some(known));
            assert_eq!(project_of("run:gone-worktree"), Some(known));
            assert_eq!(project_of("note:session"), Some(known));
            for id in ["memory:session", "note:nothing", "plan:no-repository"] {
                assert_eq!(project_of(id), None, "{id}");
            }
            assert_eq!(
                serde_json::json!(crate::backfill::unplaced(&conn).unwrap()).to_string(),
                r#"{"memory":1,"note":1,"plan":1}"#
            );
            assert_eq!(urdr::meta(&conn, "backfill").unwrap(), None);
        })
        .unwrap();
    }

    /// The step to 25 keeps each fact once: the passed tests of a run go to their own table while a task of the run is
    /// open and are lost otherwise; a research's title is the entity's title only; a memory loses the unused `mirror`.
    #[test]
    fn a_file_of_schema_24_keeps_each_fact_once() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(b, &file).unwrap();
            let c = urdr::open_fixture(&file).unwrap();
            let stages = r#"{"stages":[{"stage":"fmt"},{"stage":"nextest","rows":[{"name":"a","verdict":"pass"},{"name":"s","verdict":"skip"},{"name":"f","verdict":"fail"}]}]}"#;
            c.execute_batch(&format!(
                "insert into entity (n, id, kind, title, status, data, origin, ver, created_tx, updated_tx) values
                   (1, 'run:held', 'run', 'r', 'done', '{stages}', 'recorded', 1, 1, 1),
                   (2, 'run:free', 'run', 'r', 'done', '{stages}', 'recorded', 1, 1, 1),
                   (3, 'task:open', 'task', 't', 'open', '{{}}', 'recorded', 1, 1, 1),
                   (4, 'task:done', 'task', 't', 'done', '{{}}', 'recorded', 1, 1, 1),
                   (5, 'memory:m', 'memory', 'm', 'active', '{{\"name\":\"m\",\"description\":\"zebrafish\",\"mirror\":null}}', 'recorded', 1, 1, 1),
                   (6, 'research:r', 'research', 'R', null, '{{\"title\":\"R\"}}', 'recorded', 1, 1, 1);
                 insert into link (src, kind, dst, origin, tx_from) values
                   (1, 'ran_for', 3, 'recorded', 1), (2, 'ran_for', 4, 'recorded', 1);
                 insert into entity_vec (n, model, bits, vec, scale) values (5, 'm', x'00', x'00', 1.0);
                 drop table run_test; drop table test_name; alter table entity drop column hub;
                 update meta set value = '24' where key = 'schema';"
            ))
            .unwrap();
            drop(c);
            let rule = open_rule(b, &file);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            let text = |sql: &str| -> String { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
            for run in [1, 2] {
                assert_eq!(
                    text(&format!(
                        "select json_extract(data, '$.stages[1].rows') from entity where n = {run}"
                    )),
                    r#"[{"name":"f","verdict":"fail"}]"#
                );
            }
            assert_eq!(
                text(
                    "select group_concat(t.run || ':' || t.stage || ':' || n.name || ':' || t.skipped, ' ' \
                     order by n.name) from run_test t join test_name n on n.id = t.name"
                ),
                "1:1:a:0 1:1:s:1"
            );
            // the memory's title gets its description: found by a word of it, and embedded again
            assert_eq!(
                text("select title || ' ' || data from entity where n = 5"),
                r#"m. zebrafish {"name":"m","description":"zebrafish"}"#
            );
            assert_eq!(
                text("select group_concat(rowid) from entity_fts where entity_fts match 'zebrafish'"),
                "5"
            );
            assert!(
                urdr::graph::search::vec_stale(&conn, "m", 10)
                    .unwrap()
                    .contains(&5)
            );
            assert_eq!(
                text("select title || ' ' || data from entity where n = 6"),
                "R {}"
            );
        })
        .unwrap();
    }

    /// The step commits before the pass that follows it. A hub that stops in the pass leaves the pass's mark, and the
    /// next start runs the whole pass again. What the pass writes, the text for the search and the vectors to make
    /// again, is in the file when it commits, so a stop before the embedder runs loses nothing.
    #[test]
    fn a_stop_in_the_pass_after_the_step_is_done_again_at_the_next_start() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(b, &file).unwrap();
            let c = urdr::open_fixture(&file).unwrap();
            c.execute_batch(
                "insert into entity (n, id, kind, title, status, data, origin, ver, created_tx, updated_tx) values
                   (5, 'memory:m', 'memory', 'm', 'active', '{\"name\":\"m\",\"description\":\"zebrafish\"}', 'recorded', 1, 1, 1);
                 insert into entity_vec (n, model, bits, vec, scale) values (5, 'm', x'00', x'00', 1.0);
                 drop table run_test; drop table test_name; alter table entity drop column hub;
                 update meta set value = '24' where key = 'schema';",
            )
            .unwrap();
            drop(c);
            let rule = open_rule(b, &file);
            let title = |conn: &Connection| -> String {
                conn.query_row("select title from entity where n = 5", [], |r| r.get(0))
                    .unwrap()
            };
            let mut conn = urdr::open_fixture(&file).unwrap();
            // of this connection only, so the step before the pass does not see it in the schema
            conn.execute_batch(
                "create temp trigger stopped before update of title on entity when new.title = 'm. zebrafish'
                   begin select raise(abort, 'stopped'); end;",
            )
            .unwrap();
            let first = rule(b, &mut conn, &file);
            assert!(matches!(first, OpenOutcome::NotReady(_)), "{first:?}");
            assert_eq!(urdr::meta(&conn, "schema").unwrap(), Some(SCHEMA.to_string()));
            assert!(urdr::meta(&conn, "backfill").unwrap().is_some());
            assert_eq!(title(&conn), "m");
            drop(conn);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            drop(conn);
            // another start, before any embedder ran
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            assert_eq!(urdr::meta(&conn, "backfill").unwrap(), None);
            assert_eq!(title(&conn), "m. zebrafish");
            let found: i64 = conn
                .query_row(
                    "select count(*) from entity_fts where entity_fts match 'zebrafish'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1);
            assert!(
                urdr::graph::search::vec_stale(&conn, "m", 10)
                    .unwrap()
                    .contains(&5)
            );
        })
        .unwrap();
    }

    /// A file of schema 20 (before `spend_day`) is moved forward by the schema manager, with its rows kept.
    #[test]
    fn a_file_of_schema_20_is_moved_forward_and_keeps_its_spend() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(b, &file).unwrap();
            let c = urdr::open_fixture(&file).unwrap();
            c.execute_batch(&format!(
                "{KEYS_IN_KV}
                 drop table spend_day; alter table tx add column imported integer not null default 0;
                 update kv set value = '20' where key = 'schema';
                 insert into spend (at, job, provider, input, output, cost, status) values (1, 'j', 'p', 3, 4, 0.5, 200);"
            ))
            .unwrap();
            drop(c);
            let rule = open_rule(b, &file);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(rule(b, &mut conn, &file), OpenOutcome::Ready { schema: SCHEMA });
            let days: i64 = conn
                .query_row("select count(*) from spend_day", [], |r| r.get(0))
                .unwrap();
            let spend: i64 = conn
                .query_row("select input from spend", [], |r| r.get(0))
                .unwrap();
            assert_eq!((days, spend), (0, 3));
            assert_eq!(
                urdr::meta(&conn, "schema").unwrap(),
                Some(SCHEMA.to_string())
            );
        })
        .unwrap();
    }

    /// A file of schema 21 has the `imported` flag on its txs and the `edge` view that reads `data.was`: the step takes
    /// the column and the reading away, keeps every tx, and the view still answers.
    #[test]
    fn a_file_of_schema_21_loses_the_imported_flag_and_keeps_its_txs() {
        urdr::schema::testing::as_the_update();
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(b, &file).unwrap();
            let c = urdr::open_fixture(&file).unwrap();
            c.execute_batch(&format!(
                "{KEYS_IN_KV}
                 alter table tx add column imported integer not null default 0;
                 insert into tx (at, actor, class, imported) values (1, 'old', 'user', 1);
                 update kv set value = '21' where key = 'schema';"
            ))
            .unwrap();
            drop(c);
            let rule = open_rule(b, &file);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            let flag: i64 = conn
                .query_row(
                    "select count(*) from pragma_table_info('tx') where name = 'imported'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let kept: i64 = conn
                .query_row("select count(*) from tx where actor = 'old'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let edges: i64 = conn
                .query_row("select count(*) from edge", [], |r| r.get(0))
                .unwrap();
            assert_eq!((flag, kept, edges), (0, 1, 0));
        })
        .unwrap();
    }

    /// The text of `EDGE_VIEW` and of the step names the sentinel as a number: it is [`SENTINEL`].
    #[test]
    fn the_edge_view_names_the_sentinel() {
        assert!(EDGE_VIEW.contains(&format!("tx_to = {SENTINEL}")));
        assert!(DROP_IMPORTED.contains(&format!("tx_to = {SENTINEL}")));
    }

    /// work.db is a source store: a file of another schema, older or newer, is refused at hub start and left as it is
    /// (the doctor names `ratatoskr store reset work.db`); a file of this schema is kept.
    #[test]
    fn a_work_db_that_fails_at_hub_start_is_refused_and_not_ready() {
        saman::entry(|b| {
            for found in [19_u32, 99] {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                make_file(b, &file).unwrap();
                let c = urdr::open_fixture(&file).unwrap();
                c.execute("update meta set value = ?1 where key = 'schema'", [found])
                    .unwrap();
                c.execute("insert into event (at, kind) values (1.0, 'old')", [])
                    .unwrap();
                drop(c);
                let before = eitri::fs::read(b, &file).unwrap();
                let rule = open_rule(b, &file);
                let mut conn = urdr::open_fixture(&file).unwrap();
                let OpenOutcome::NotReady(text) = rule(b, &mut conn, &file) else {
                    panic!("schema {found}: the store must not be ready");
                };
                // an older one is moved by the update's step; a newer one has no step
                let fix = if found < SCHEMA {
                    "drgnx store apply"
                } else {
                    "drgnx store reset work.db"
                };
                assert!(text.contains(fix), "{text}");
                drop(conn);
                assert_eq!(
                    eitri::fs::read(b, &file).unwrap(),
                    before,
                    "schema {found}: untouched"
                );
            }
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            make_file(b, &file).unwrap();
            let before = urdr::meta(&urdr::open_fixture(&file).unwrap(), "instance").unwrap();
            let rule = open_rule(b, &file);
            let mut conn = urdr::open_fixture(&file).unwrap();
            assert_eq!(
                rule(b, &mut conn, &file),
                OpenOutcome::Ready { schema: SCHEMA }
            );
            assert_eq!(urdr::meta(&conn, "instance").unwrap(), before);
            assert_eq!(urdr::meta(&conn, "rebuilt").unwrap(), None);
        })
        .unwrap();
    }

    /// A `work.db` that must be there: the rule refuses a missing and an empty one and makes nothing, for the writer too; it
    /// takes the file that is put at the place later.
    #[test]
    fn a_work_db_that_must_exist_is_refused_until_it_is_there() {
        saman::entry(|b| {
            for empty in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("work.db");
                if empty {
                    eitri::fs::write(b, &file, "").unwrap();
                }
                let before = eitri::fs::read(b, &file).ok();
                let rule = open_rule_of(b, &file, true);
                let opts = urdr::graph::WriterOpts {
                    must_exist: true,
                    ..urdr::graph::WriterOpts::default()
                };
                let (writer, handle) =
                    urdr::graph::Writer::spawn(b, &file, opts, rule.clone()).unwrap();
                let state = handle.state();
                assert!(matches!(state, urdr::StoreState::NotReady(_)), "{state:?}");
                writer.shutdown();
                assert!(eitri::fs::read(b, &file).ok() == before, "nothing is made");
                let mut conn = urdr::open_memory().unwrap();
                let OpenOutcome::NotReady(text) = rule(b, &mut conn, &file) else {
                    panic!("a missing work.db is not ready");
                };
                assert!(text.contains("missing or empty"), "{text}");
                assert!(eitri::fs::read(b, &file).ok() == before, "nothing is made");
                make_file(b, &file).unwrap();
                let mut conn = urdr::open_fixture(&file).unwrap();
                assert_eq!(
                    rule(b, &mut conn, &file),
                    OpenOutcome::Ready { schema: SCHEMA }
                );
            }
        })
        .unwrap();
    }
}
