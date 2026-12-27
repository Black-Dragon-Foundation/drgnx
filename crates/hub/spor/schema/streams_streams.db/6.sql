-- drgnx schema dump: streams/streams.db at 6 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE streams(
  id integer primary key, task integer, parent integer, base_version text not null default '[]', branch text,
  state_json text not null, seg_num integer not null default 0, seg_len integer not null default 0, repo blob);
CREATE TABLE writers(
  id blob primary key, kind text not null, name text not null, machine text not null, unique(kind, name, machine));
CREATE TABLE doc_index(
  stream integer not null, doc integer not null, count integer not null, segment integer not null,
  offset integer not null, primary key(stream, doc)) without rowid;
CREATE TABLE seals(
  stream integer not null, first_writer blob not null, first_seq integer not null, count integer not null,
  hash blob not null, sig blob not null, primary key(stream, first_writer, first_seq));
CREATE TABLE causes(
  stream integer not null, first_writer blob not null, first_seq integer not null, count integer not null,
  cause_json text not null, primary key(stream, first_writer, first_seq));
CREATE TABLE journal_pos(
  root text not null, doc integer not null, segment integer not null, offset integer not null,
  primary key(root, doc)) without rowid;
CREATE TABLE stream_setting(
  stream integer not null, key text not null, value_json text not null, primary key(stream, key)) without rowid;
CREATE TABLE stream_worktree(stream integer primary key, state_json text not null);
CREATE TABLE reverts(id integer primary key, session text not null, stream integer not null, seq integer not null, plan text not null,state_json text not null, held_json text not null default '[]');
CREATE INDEX reverts_session on reverts(session);
CREATE TABLE quarantine(root text not null, doc integer not null, segment integer not null, offset integer not null, why text not null,at integer not null, event blob, primary key(root, doc, segment, offset)) without rowid;
CREATE TABLE overlay(stream integer primary key, key text not null, worktree text not null, state text not null, data text not null);
CREATE INDEX overlay_key on overlay(key, worktree);
CREATE TABLE writer_top(writer blob primary key, next integer not null);
CREATE TABLE seq_folded(stream integer not null, writer blob not null, first integer not null, last integer not null, exact integer not null,primary key(stream, writer, exact, first));
CREATE UNIQUE INDEX streams_branch on streams(repo, branch) where branch is not null;
CREATE TABLE journal_base(root text not null, doc integer not null, segment integer not null, offset integer not null, hash blob not null,stream integer not null, anchor text, why text, unsaved integer not null, rel text, replaces text,stream_doc integer not null,primary key(root, doc, segment, offset)) without rowid;
CREATE TABLE unknown(root text not null, doc integer not null, why text not null, primary key(root, doc)) without rowid;
CREATE TABLE on_disk(stream integer not null, doc integer not null, n integer not null, hash blob not null, version text not null,primary key(stream, doc, n)) without rowid;
CREATE TABLE outbox(effect_id integer primary key autoincrement, store text not null, kind text not null, payload text not null, delivery text not null, state text not null default 'pending', at integer not null);
CREATE INDEX outbox_state on outbox(store, state);
CREATE TABLE version(store text primary key, value integer not null) without rowid;
CREATE TABLE req(store text not null, actor text not null, req text not null, body text not null, at integer not null, primary key(store, actor, req)) without rowid;
CREATE INDEX req_at on req(store, at);
