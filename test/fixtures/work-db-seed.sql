-- Test setups write rows as schema 6 kept them (`insert into node ...`, `jtask`, `jdep`, `decision`, `edge`, `meta`,
-- `file`). The views of those names are read-only, so these triggers turn such an insert into the graph's rows, for the
-- length of a test's setup: run this after work-db.sql, run the setup, then work-db-unseed.sql. The hub never has them.

create trigger seed_node instead of insert on node begin
  insert into tx (at, actor, class) values (coalesce(new.updated, 1.0), 'hub', 'system');
  insert into entity (id, kind, title, status, source, data, origin, ver, created_tx, updated_tx)
  values (new.id, new.kind, new.title, new.status, new.source,
          json_patch(coalesce(new.data, '{}'),
                     json_object('path', new.path, 'line', new.line, 'parent', new.parent, 'ord', new.ord)),
          'recorded', 1, last_insert_rowid(), last_insert_rowid());
end;

create trigger seed_jtask instead of insert on jtask begin
  insert into tx (at, actor, class) values (1.0, 'hub', 'system');
  insert into entity (id, kind, title, status, assignee, lease_until, data, origin, ver, created_tx, updated_tx)
  values ('task:' || new.id, 'task', new.title, new.status, new.agent, new.lease_until,
          json_patch(coalesce(new.data, '{}'), json_object('job', new.job, 'n', new.n, 'role', new.role)),
          'recorded', 1, last_insert_rowid(), last_insert_rowid());
end;

create trigger seed_decision instead of insert on decision begin
  insert into tx (at, actor, class) values (coalesce(new.at, 1.0), 'hub', 'system');
  insert into entity (id, kind, title, body, status, data, origin, ver, created_tx, updated_tx)
  values ('decision:' || new.n, 'decision', new.subject, new.reason, new.status,
          json_object('n', new.n, 'kind', new.kind, 'task', new.task, 'paths', new.paths, 'author', new.author,
                      'replaces', new.replaces, 'at', new.at, 'ver', new.ver, 'job', new.job,
                      'sources', new.sources),
          'recorded', 1, last_insert_rowid(), last_insert_rowid());
end;

create trigger seed_jdep instead of insert on jdep begin
  insert or ignore into tx (id, at, actor, class) values (1, 1.0, 'hub', 'system');
  insert into link (src, kind, dst, origin, tx_from)
  select d.n, 'blocks', t.n, 'recorded', 1
  from entity d, entity t where d.id = 'task:' || new.dep and t.id = 'task:' || new.task;
end;

create trigger seed_edge instead of insert on edge begin
  insert or ignore into tx (id, at, actor, class) values (1, 1.0, 'hub', 'system');
  insert into link (src, kind, dst, data, origin, source, tx_from)
  select s.n,
         case when new.kind in ('derives', 'implements') then new.kind
              when new.kind = 'on-branch' then 'on_branch' else 'relates' end,
         d.n,
         case when new.kind in ('derives', 'implements', 'on-branch') then null
              else json_object('was', new.kind) end,
         new.origin, new.source, 1
  from entity s, entity d
  where s.id in (new.src, 'file:' || new.src) and d.id in (new.dst, 'file:' || new.dst);
end;

create trigger seed_meta instead of insert on meta begin
  insert or replace into kv (key, value) values (new.key, new.value);
end;

create trigger seed_file instead of insert on file begin
  insert or replace into parsed_file (path, mtime) values (new.path, new.mtime);
end;
