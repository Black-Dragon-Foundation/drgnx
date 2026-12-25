-- work.db as the hub makes it (norn::schema, schema 21): the graph, the coordination tables, the views.
-- A test or conformance case that puts a work.db in place before the hub starts runs this first (`sql_file`); the hub
-- then opens it as it is. `the_fixture_is_the_schema` (norn::schema) fails when it drifts from the code.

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

create table if not exists entity_vec_skip (
  n integer not null, model text not null, ver integer not null, reason text not null,
  primary key (n, model)) without rowid;
create table test_name (id integer primary key, name text not null unique);
create table run_test (
  run integer not null, stage integer not null, name integer not null, skipped integer not null,
  unique (run, stage, name));
create index run_test_name on run_test(name);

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
create table meta(key text primary key, value text not null);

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

create table spend_day (day integer not null, job text, task text, agent text, provider text, model text,
  input integer not null, output integer not null, cost real not null, requests integer not null, tx integer);
create index spend_day_job on spend_day(job);

create view node as
select e.id as id, e.kind as kind, e.title as title,
  json_extract(e.data, '$.path') as path,
  json_extract(e.data, '$.line') as line,
  e.status as status,
  coalesce(json_extract(e.data, '$.parent'),
           (select p.id from link l join entity p on p.n = l.src
            where l.dst = e.n and l.kind = 'parent_of' and l.tx_to = 4611686018427387904
              and p.retired_tx is null order by l.id limit 1)) as parent,
  json_extract(e.data, '$.ord') as ord,
  e.source as source,
  nullif(json_remove(e.data, '$.path', '$.line', '$.parent', '$.ord'), '{}') as data,
  (select t.at from tx t where t.id = e.updated_tx) as updated
from entity e
where e.retired_tx is null
  and (e.kind in ('spec', 'plan', 'step', 'todo', 'ruling', 'commit', 'branch')
       or (e.kind = 'task' and json_extract(e.data, '$.job') is null));

create view edge as
select case when s.kind = 'file' then substr(s.id, 6) else s.id end as src,
  case when d.kind = 'file' then substr(d.id, 6) else d.id end as dst,
  case l.kind when 'on_branch' then 'on-branch' else l.kind end as kind,
  l.origin as origin,
  l.source as source
from link l join entity s on s.n = l.src join entity d on d.n = l.dst
where l.tx_to = 4611686018427387904 and s.retired_tx is null and d.retired_tx is null
  and l.kind in ('derives', 'implements', 'on_branch');

create view jtask as
select substr(e.id, 6) as id,
  json_extract(e.data, '$.job') as job,
  json_extract(e.data, '$.n') as n,
  e.title as title,
  json_extract(e.data, '$.role') as role,
  e.status as status,
  e.assignee as agent,
  e.lease_until as lease_until,
  nullif(json_remove(e.data, '$.job', '$.n', '$.role'), '{}') as data
from entity e
where e.retired_tx is null and e.kind = 'task' and substr(e.id, 1, 6) <> 'task:/'
  and json_extract(e.data, '$.job') is not null;

create view jdep as
select substr(t.id, 6) as task, substr(d.id, 6) as dep
from link l join entity d on d.n = l.src join entity t on t.n = l.dst
where l.kind = 'blocks' and l.tx_to = 4611686018427387904 and d.retired_tx is null and t.retired_tx is null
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
            where l.src = e.n and l.kind = 'supersedes' and l.tx_to = 4611686018427387904),
           json_extract(e.data, '$.replaces')) as replaces,
  json_extract(e.data, '$.at') as at,
  json_extract(e.data, '$.ver') as ver,
  json_extract(e.data, '$.job') as job,
  json_extract(e.data, '$.sources') as sources
from entity e
where e.retired_tx is null and e.kind = 'decision';

insert into meta (key, value) values ('schema', '25');
insert into meta (key, value) values ('compat-read', '6');
insert into meta (key, value) values ('instance', 'fixture');
