-- drgnx schema dump: hub/history.db at 3 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE session (
  key text primary key, provider text not null, sid text not null, path text not null unique, cwd text,
  title text not null, branch text, started text, updated text, turns integer not null, size integer not null,
  mtime integer not null, off integer not null, entries integer not null, lines integer not null,
  unknown integer not null, by_program integer not null);
CREATE VIRTUAL TABLE turn using fts5(key unindexed, idx unindexed, text);
