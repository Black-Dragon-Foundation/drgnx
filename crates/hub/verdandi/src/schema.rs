//! `history.db`'s schema, as data: one chain for the file, run by `urdr::schema` (a backup first, forward steps in one
//! transaction, a refusal for a newer file). The number is in `meta.schema`.

/// The records and their parents, the documents with their updates and snapshots per branch, the peers, the branches (with
/// the folder a worktree's branch was made for, so a sweep can freeze the branch of a worktree that is gone), the pending
/// revert and the stored previews; where text applied by diff came from (`provenance`: the source's element ids, per
/// record); anchors (a cursor on an element id, the version it was made at, who asked; `op` is the newest record then, 0:
/// none, the oldest history the anchor still needs); and where compaction cut a document's history on a branch (`doc_cut`:
/// records up to and including `op` are past it).
const SCHEMA: &str = "
create table op(
  id integer primary key, kind text not null, author integer not null, cause_json text not null,
  spans_blob blob not null, view_blob blob not null, git text, summary text not null, at real not null);
create table op_parent(
  op integer not null references op(id), parent integer not null references op(id),
  primary key (op, parent)) without rowid;
create table doc(id integer primary key, path text not null unique, created real not null,
  class text not null default 'text');
create table branch(
  id integer primary key, name text not null unique, kind text not null check (kind in ('wt', 'fork', 'undone')),
  base_commit text, frontier_blob blob, frozen_at real, pinned integer not null default 0, root text);
create table doc_update(
  doc integer not null references doc(id), branch integer not null references branch(id), seq integer not null,
  bytes blob not null, primary key (doc, branch, seq)) without rowid;
create table doc_snapshot(
  doc integer not null references doc(id), branch integer not null references branch(id),
  upto_seq integer not null, bytes blob not null, primary key (doc, branch)) without rowid;
create table peer(id integer primary key, author_json text not null, branch integer references branch(id));
create table pending(op integer primary key references op(id), json text not null, at real not null);
create table preview(
  id integer primary key, branch integer not null references branch(id), frontier_blob blob not null,
  json text not null, at real not null);
create table provenance(op integer primary key references op(id), spans_blob blob not null);
create table anchor(
  id integer primary key, doc integer not null references doc(id), branch integer not null references branch(id),
  cursor_blob blob not null, frontier_blob blob not null, op integer not null, owner text not null);
create table doc_cut(
  doc integer not null references doc(id), branch integer not null references branch(id), op integer not null,
  primary key (doc, branch)) without rowid;
";

/// The records' tables, then urdr's general ones: the outbox (§8.1 of the data-flow design: the effects a record
/// causes), the version counter (§8.5: `put_op` bumps it in its transaction) and the kept outcomes of `(actor, req)`
/// commands (§8.2). One chain for the file.
fn create() -> String {
    format!(
        "{SCHEMA}\n{}\n{}\n{}",
        urdr::outbox::SCHEMA,
        urdr::version::SCHEMA,
        urdr::req::SCHEMA
    )
}

/// The edit history's schema chain: a source store (the user's edit history), the number in `meta.schema`. A file below
/// 10 or unreadable is refused at hub start; a newer one is never touched.
pub static SCHEMA_CHAIN: urdr::Schema = urdr::Schema {
    file: "history/<project>/history.db",
    place: urdr::schema::Place::Pattern(urdr::schema::Root::State, "hub/history/*/history.db"),
    class: urdr::schema::Class::Source,
    number: urdr::schema::NumberIn::Meta,
    base: 10,
    create,
    steps: &[],
    refill: urdr::schema::Refill::None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA_CHAIN));
