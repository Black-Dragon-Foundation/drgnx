-- drgnx schema dump: history/<project>/history.db at 10 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE op(
  id integer primary key, kind text not null, author integer not null, cause_json text not null,
  spans_blob blob not null, view_blob blob not null, git text, summary text not null, at real not null);
CREATE TABLE op_parent(
  op integer not null references op(id), parent integer not null references op(id),
  primary key (op, parent)) without rowid;
CREATE TABLE doc(id integer primary key, path text not null unique, created real not null,
  class text not null default 'text');
CREATE TABLE branch(
  id integer primary key, name text not null unique, kind text not null check (kind in ('wt', 'fork', 'undone')),
  base_commit text, frontier_blob blob, frozen_at real, pinned integer not null default 0, root text);
CREATE TABLE doc_update(
  doc integer not null references doc(id), branch integer not null references branch(id), seq integer not null,
  bytes blob not null, primary key (doc, branch, seq)) without rowid;
CREATE TABLE doc_snapshot(
  doc integer not null references doc(id), branch integer not null references branch(id),
  upto_seq integer not null, bytes blob not null, primary key (doc, branch)) without rowid;
CREATE TABLE peer(id integer primary key, author_json text not null, branch integer references branch(id));
CREATE TABLE pending(op integer primary key references op(id), json text not null, at real not null);
CREATE TABLE preview(
  id integer primary key, branch integer not null references branch(id), frontier_blob blob not null,
  json text not null, at real not null);
CREATE TABLE provenance(op integer primary key references op(id), spans_blob blob not null);
CREATE TABLE anchor(
  id integer primary key, doc integer not null references doc(id), branch integer not null references branch(id),
  cursor_blob blob not null, frontier_blob blob not null, op integer not null, owner text not null);
CREATE TABLE doc_cut(
  doc integer not null references doc(id), branch integer not null references branch(id), op integer not null,
  primary key (doc, branch)) without rowid;
CREATE TABLE outbox(effect_id integer primary key autoincrement, store text not null, kind text not null, payload text not null, delivery text not null, state text not null default 'pending', at integer not null);
CREATE INDEX outbox_state on outbox(store, state);
CREATE TABLE version(store text primary key, value integer not null) without rowid;
CREATE TABLE req(store text not null, actor text not null, req text not null, body text not null, at integer not null, primary key(store, actor, req)) without rowid;
CREATE INDEX req_at on req(store, at);
