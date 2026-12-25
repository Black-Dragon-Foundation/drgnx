//! Schema 7's graph tables as data (Task 2; storage §5.2 exactly, plus `tx.answer` (call 3), `entity_vec.model`
//! (Task 0's ruling: `search::vec_stale` lists entities without a vector of a model; the key is `(n, model)`, so
//! each embedder keeps its own vectors and switching between a server and the built-in model embeds nothing again) and `entity_hist`'s lease,
//! `origin` and `retired_tx` (URDR-HIST-RETIRED-1: an as-of read shows a version's retirement and lease as they were)).

/// `entity_vec_skip` (Hrafn batch 5, F6): entity N at version VER is not sent to the fingerprint MODEL, and why
/// (`denied`: the deny-list keeps it from the provider). `search::vec_stale` passes over an entity whose row names its
/// current version. Idempotent (`if not exists`): a new file has it from [`GRAPH_DDL`], an older work.db gets it from
/// its schema step (`norn::migrate19`).
macro_rules! entity_vec_skip_ddl {
    () => {
        "
create table if not exists entity_vec_skip (
  n integer not null, model text not null, ver integer not null, reason text not null,
  primary key (n, model)) without rowid;
"
    };
}

/// The tables of the passed tests' names ([`super::passed`]). Not `without rowid`: SQLite's update hook passes over
/// such a table.
macro_rules! run_test_ddl {
    () => {
        "
create table test_name (id integer primary key, name text not null unique);
create table run_test (
  run integer not null, stage integer not null, name integer not null, skipped integer not null,
  unique (run, stage, name));
create index run_test_name on run_test(name);
"
    };
}

/// The DDL of `entity_vec_skip` alone, for the schema step that adds it.
pub const ENTITY_VEC_SKIP_DDL: &str = entity_vec_skip_ddl!();

/// The graph tables and their indexes: `tx`, `entity`, `entity_hist`, `link`, `link_stat`, `entity_fts`
/// (contentless, with delete, `secure-delete` set at creation), `entity_vec`, `entity_vec_skip`, `project_alias`,
/// `excise_log`.
///
/// Run it once with `execute_batch` on a database that has none of them. No triggers and no foreign keys: the
/// primitives in [`super::entity`] and [`super::link`] write versions, FTS rows and stats in the caller's tx.
pub const GRAPH_DDL: &str = concat!(
    "
create table tx (
  id integer primary key,
  at real not null,
  actor text not null,
  class text not null,
  session text, profile text, job text,
  project integer,
  tool text,
  req text,
  state text not null default 'committed',
  reverts integer,
  note text,
  answer text);
create index tx_at on tx(at);
create unique index tx_req on tx(actor, req) where req is not null;

create table entity (
  n integer primary key,
  id text not null unique,
  kind text not null,
  project integer,
  title text, status text, body text,
  priority integer, assignee text,
  lease_holder text, lease_epoch integer not null default 0, lease_until real,
  data text not null default '{}' check (json_valid(data)),
  field_tx text not null default '{}',
  origin text not null,
  source text,
  ver integer not null,
  created_tx integer not null, updated_tx integer not null, retired_tx integer,
  hub integer not null default 0 check (hub = 0 or (hub = 1 and project is null)));
create index entity_kind on entity(project, kind, status);
create index entity_assignee on entity(assignee) where assignee is not null;
create index entity_source on entity(source);

create table entity_hist (
  n integer not null, ver integer not null, tx_from integer not null, tx_to integer not null,
  kind text, project integer, title text, status text, body text,
  priority integer, assignee text, data text, field_tx text,
  lease_holder text, lease_epoch integer, lease_until real, origin text, retired_tx integer,
  primary key (n, ver));
create index entity_hist_tx on entity_hist(n, tx_to);

create table link (
  id integer primary key,
  src integer not null, kind text not null, dst integer not null,
  data text check (data is null or json_valid(data)),
  origin text not null, source text,
  tx_from integer not null,
  tx_to integer not null default 4611686018427387904);
create unique index link_cur on link(src, kind, dst) where tx_to = 4611686018427387904;
create index link_out on link(src, kind, tx_to, tx_from);
create index link_in  on link(dst, kind, tx_to, tx_from);

create table link_stat (
  src integer not null, kind text not null, dst integer not null,
  count integer not null, first_tx integer not null, last_tx integer not null,
  primary key (src, kind, dst)) without rowid;

create virtual table entity_fts using fts5(title, body, content='', contentless_delete=1);
insert into entity_fts(entity_fts, rank) values('secure-delete', 1);

create table entity_vec (
  n integer not null, model text not null, bits blob, vec blob, scale real,
  primary key (n, model)) without rowid;
create table project_alias (slug text primary key, project integer not null, tx integer not null);
create table excise_log (tx integer primary key, target text not null, fields text, reason text);
",
    entity_vec_skip_ddl!(),
    run_test_ddl!()
);

/// A current link's `tx_to`: 2^62.
pub const SENTINEL: i64 = 1 << 62;

/// The graph write of work schema 24's step (`norn::schema`; the allocator, 2026-12-20: a runner's `profile` became its
/// `role`): each runner record gets the role of its profile (`workstation` is `shared`, `dedicated` stays) in place of
/// the profile, in the current row (the record's history keeps the old field). It is here because only this module
/// writes the graph tables.
pub const RUNNER_ROLE_STEP: &str = "
update entity set data = json_remove(
    json_set(data, '$.role',
        case json_extract(data, '$.profile') when 'workstation' then 'shared' else 'dedicated' end),
    '$.profile')
where kind = 'runner' and json_extract(data, '$.profile') is not null;
";

/// The first part of schema 25: an entity may be the hub's own, which is not the same as one whose project no fact
/// says; and the records made without a project are to be placed, which the mark asks of the writer's opening rule.
macro_rules! project_home_step {
    () => {
        "
alter table entity add column hub integer not null default 0 check (hub = 0 or (hub = 1 and project is null));
update entity set hub = 1 where project is null and (
    kind in ('project', 'grant', 'binding', 'flake', 'runner', 'cloud_spend', 'key_sent', 'key_use', 'key_lease',
             'source', 'entity', 'agent', 'anchor')
    or (kind in ('memory', 'research', 'finding') and json_extract(data, '$.scope') = 'org'));
insert into meta (key, value) values ('backfill', 'project');
"
    };
}

/// The names of the passed and skipped tests of each run that an open task holds go to [`super::passed`]'s tables.
macro_rules! keep_held_names {
    () => {
        "
insert or ignore into test_name (name)
select json_extract(r.value, '$.name')
from entity e, json_each(e.data, '$.stages') s, json_each(s.value, '$.rows') r
where e.kind = 'run' and e.retired_tx is null and json_extract(r.value, '$.verdict') in ('pass', 'skip')
  and exists (select 1 from link l join entity t on t.n = l.dst
    where l.src = e.n and l.kind = 'ran_for' and l.tx_to = 4611686018427387904 and t.kind = 'task'
      and t.retired_tx is null and coalesce(t.status, '') not in ('done', 'accepted', 'dropped', 'parked', 'superseded'));
insert or ignore into run_test (run, stage, name, skipped)
select e.n, s.key, n.id, json_extract(r.value, '$.verdict') = 'skip'
from entity e, json_each(e.data, '$.stages') s, json_each(s.value, '$.rows') r
  join test_name n on n.name = json_extract(r.value, '$.name')
where e.kind = 'run' and e.retired_tx is null and json_extract(r.value, '$.verdict') in ('pass', 'skip')
  and exists (select 1 from link l join entity t on t.n = l.dst
    where l.src = e.n and l.kind = 'ran_for' and l.tx_to = 4611686018427387904 and t.kind = 'task'
      and t.retired_tx is null and coalesce(t.status, '') not in ('done', 'accepted', 'dropped', 'parked', 'superseded'));
"
    };
}

/// The data of every run of TABLE keeps the rows of its failed tests only.
macro_rules! strip_passed {
    ($table:literal) => {
        concat!(
            "update ",
            $table,
            " set data = json_set(data, '$.stages', json((
  select json_group_array(json(case
    when not exists (select 1 from json_each(s.value, '$.rows') r
                     where json_extract(r.value, '$.verdict') in ('pass', 'skip')) then s.value
    when not exists (select 1 from json_each(s.value, '$.rows') r
                     where json_extract(r.value, '$.verdict') not in ('pass', 'skip'))
      then json_remove(s.value, '$.rows')
    else json_set(s.value, '$.rows', json((select json_group_array(json(r.value)) from json_each(s.value, '$.rows') r
                                           where json_extract(r.value, '$.verdict') not in ('pass', 'skip'))))
  end))
  from json_each(data, '$.stages') s)))
where kind = 'run' and json_type(data, '$.stages') = 'array';
"
        )
    };
}

/// A research's title is the entity's title only, in every version of TABLE; a memory's `mirror` was never written.
macro_rules! title_once {
    ($table:literal) => {
        concat!(
            "update ",
            $table,
            " set title = coalesce(json_extract(data, '$.title'), title), data = json_remove(data, '$.title')
where kind = 'research';
update ",
            $table,
            " set data = json_remove(data, '$.mirror') where kind = 'memory';
"
        )
    };
}

/// The `work.db` step of schema 25 (run by norn's schema chain): the project of each entity, and each fact kept once.
pub const SCHEMA_25_STEP: &str = concat!(
    project_home_step!(),
    run_test_ddl!(),
    keep_held_names!(),
    strip_passed!("entity"),
    strip_passed!("entity_hist"),
    title_once!("entity"),
    title_once!("entity_hist")
);

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn loaded() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(GRAPH_DDL).unwrap();
        conn
    }

    fn plan(conn: &Connection, sql: &str) -> String {
        let mut stmt = conn.prepare(&format!("explain query plan {sql}")).unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows.join(" | ")
    }

    #[test]
    fn ddl_loads_and_plans_current_reads_on_link_cur() {
        let conn = loaded();
        let sql = format!(
            "select dst from link where src = 1 and kind = 'blocks' and dst = 2 and tx_to = {SENTINEL}"
        );
        let p = plan(&conn, &sql);
        assert!(p.contains("link_cur"), "plan: {p}");
        let sql = format!(
            "select src from link where dst = 2 and kind = 'blocks' and tx_to = {SENTINEL}"
        );
        let p = plan(&conn, &sql);
        assert!(p.contains("link_in"), "plan: {p}");
    }

    #[test]
    fn as_of_reads_plan_on_link_out() {
        let conn = loaded();
        let p = plan(
            &conn,
            "select dst from link where src = 1 and kind = 'blocks' and tx_to > 5 and tx_from <= 5",
        );
        assert!(p.contains("link_out"), "plan: {p}");
    }

    #[test]
    fn secure_delete_is_on() {
        let conn = loaded();
        let on: i64 = conn
            .query_row(
                "select count(*) from entity_fts_config where k = 'secure-delete' and v = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(on, 1);
    }
}
