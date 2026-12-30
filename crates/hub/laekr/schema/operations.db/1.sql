-- drgnx schema dump: operations.db at 1 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE op(id integer primary key, checkout text not null, kind text not null, state text not null,
  session text not null, name text not null, call text not null, turn integer not null, entry integer not null,
  at real not null, ended real, before text, after text, data text not null);
CREATE INDEX op_checkout on op(checkout, state);
CREATE INDEX op_session on op(session, turn);
CREATE TABLE path(op integer not null, path text not null, from_path text, from_mode integer not null,
  to_mode integer not null, from_blob text not null, to_blob text not null, proof text not null,
  primary key(op, path)) without rowid;
CREATE INDEX path_path on path(path);
CREATE TABLE review(session text not null, path text not null, open integer not null,
  primary key(session, path)) without rowid;
CREATE TABLE run(operation integer primary key, session text not null, data text not null, seen integer not null);
CREATE TABLE untold(id integer primary key, session text not null, operation integer not null,
  names text not null, back integer not null);
CREATE TABLE intent(id integer primary key, checkout text not null, data text not null);
CREATE TABLE counter(key text primary key, n integer not null) without rowid;
