-- drgnx schema dump: runtime.db at 13 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE proc(id integer primary key, purpose text not null, pid integer, start_time integer, pgid integer, boot_id text, at real);
CREATE TABLE msession(sid text primary key, agent text not null, job text, task text, cwd text, owner integer not null, owner_start integer not null, at real not null, profile text, tools text);
CREATE TABLE registration(hash text primary key, class text not null default 'agent', listener text not null, job text, task text, agent text, chain text not null, budget real, openrouter text, owner integer, owner_start integer, at real not null);
CREATE TABLE kv(key text primary key, value text not null);
CREATE TABLE asession(sid text primary key, name text not null, profile text not null, role text, cwd text, task text, job text, acp text, enforced integer not null default 0, parent text, at real not null, life text, since integer, turn text, holds text, queue text, meta text, relaunches text, rev integer, ended_at integer, machine text);
CREATE INDEX asession_ended on asession(ended_at);
CREATE TABLE op(folder text not null, kind text not null, at real not null, primary key(folder, kind));
CREATE TABLE wake(job text primary key, session text not null, at real not null);
CREATE TABLE delegation(sid text primary key, cells text not null, at real not null);
CREATE TABLE plugin(name text primary key, hash text not null, approved_hash text, approved_at real, enabled integer not null default 1, approved_reach text);
CREATE TABLE plugin_kv(plugin text not null, key text not null, value blob not null, primary key(plugin, key));
CREATE TABLE outbox(effect_id integer primary key autoincrement, store text not null, kind text not null, payload text not null, delivery text not null, state text not null default 'pending', at integer not null);
CREATE INDEX outbox_state on outbox(store, state);
CREATE TABLE version(store text primary key, value integer not null) without rowid;
CREATE TABLE req(store text not null, actor text not null, req text not null, body text not null, at integer not null, primary key(store, actor, req)) without rowid;
CREATE INDEX req_at on req(store, at);
CREATE TABLE agent_session(key text primary key, state text not null);
