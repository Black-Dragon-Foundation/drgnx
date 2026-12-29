//! `streams.db`'s schema, as data: one chain for the file, run by `urdr::schema` (a backup first, forward steps in one
//! transaction, a refusal for a newer file). The number is in `meta.schema`.

/// The streams, the writers' registry, the per-document index, the seals, the causes (one row for each taken batch), how far
/// the hub has read each editor journal, the stream-level settings, and the sequence floors (step 6 replaces them).
///
/// - `streams.base_version`: the parent's version a fork was made at (a JSON list of `writer:seq`); `seg_num` and `seg_len`:
///   the last segment of the stream's log and the bytes of it a commit holds (a restart cuts what is past them).
/// - `quarantine` (step 4): the journal records intake skipped.
/// - `stream_worktree` (step 2): the state of a stream's worktree on disk (`WorktreeState`, as JSON); no row is `Absent`.
/// - `doc_index.count`: the events of the document in the stream's own log; `segment` and `offset`: where its first one is.
const SCHEMA: &str = "
create table streams(
  id integer primary key, task integer, parent integer, base_version text not null default '[]', branch text,
  state_json text not null, seg_num integer not null default 0, seg_len integer not null default 0);
create unique index streams_branch on streams(branch) where branch is not null;
create table writers(
  id blob primary key, kind text not null, name text not null, machine text not null, unique(kind, name, machine));
create table doc_index(
  stream integer not null, doc integer not null, count integer not null, segment integer not null,
  offset integer not null, primary key(stream, doc)) without rowid;
create table seals(
  stream integer not null, first_writer blob not null, first_seq integer not null, count integer not null,
  hash blob not null, sig blob not null, primary key(stream, first_writer, first_seq));
create table causes(
  stream integer not null, first_writer blob not null, first_seq integer not null, count integer not null,
  cause_json text not null, primary key(stream, first_writer, first_seq));
create table journal_pos(
  root text not null, doc integer not null, segment integer not null, offset integer not null,
  primary key(root, doc)) without rowid;
create table stream_setting(
  stream integer not null, key text not null, value_json text not null, primary key(stream, key)) without rowid;
create table seq_floor(
  stream integer not null, writer blob not null, seq integer not null, primary key(stream, writer)) without rowid;
";

/// 1 to 2 (the stream worktrees, editing model Task 15): the state of a stream's worktree on disk. A stream of an older
/// file has no row, which is `Absent`: its worktree is made again when it is wanted.
const STEP_2: &str = "\
create table stream_worktree(\
 stream integer primary key, state_json text not null);";

/// 2 to 3 (the reverts, editing model Batch 7): one row for each "revert to a step", its card (`plan`, JSON), its state
/// (`state_json`: planned, running at a step, done, failed with a reason) and the jobs whose returned patches it kept
/// (`held_json`, a JSON list). The state and the held list change only through `StreamEvent::Revert`.
const STEP_3: &str = "\
create table reverts(\
 id integer primary key, session text not null, stream integer not null, seq integer not null, plan text not null,\
 state_json text not null, held_json text not null default '[]');\
create index reverts_session on reverts(session);";

/// 3 to 4 (the quarantine, editing model Batch 10b): one row for each record of an editor journal that intake skipped, where
/// it is (`root`, `doc`, `segment`, `offset`), why (`why`: `undecodable:<text>` or `missing-parent:<event id>`) and when
/// (`at`, ms). Written only by a take (`StreamEvent::Take`), in the same transaction as the journal position that moves
/// past the record.
const STEP_4: &str = "\
create table quarantine(\
 root text not null, doc integer not null, segment integer not null, offset integer not null, why text not null,\
 at integer not null, primary key(root, doc, segment, offset)) without rowid;";

/// 4 to 5 (the session overlays, agent workbench Task 9): one row for each overlay stream: the session's key, its worktree,
/// the state's word and its data (JSON). Written only by `StreamEvent::Overlay`.
const STEP_5: &str = "\
create table overlay(\
 stream integer primary key, key text not null, worktree text not null, state text not null, data text not null);\
create index overlay_key on overlay(key, worktree);";

/// 5 to 6 (the event numbers): an event id is one in the whole store, so each writer has one top for all streams
/// (`writer_top`, raised by the take that uses a number), and a compaction writes the exact ranges it folded
/// (`seq_folded`) and not one floor, which counts the numbers of other streams as held. A writer that is there already
/// starts at 2^40: far above each number it has used (no segment is read), and exact in JSON (below 2^53). A floor that
/// is there does not know its gaps: it is a range with `exact` 0.
///
/// The same step, for typed text from an editor's journal: `quarantine.event` is the whole event of a row that has one, or
/// the payload of a record that does not decode.
/// `journal_base` has a row for each `Base` record that the intake took: the version (`anchor`) that the typed events
/// after it stand on, why the document's text is not known (`why`), and whether events taken under it are in no saved
/// file (`unsaved`); `rel` is the file's path below its project, and `replaces` an event that was kept out of the stream,
/// which a later event may name and which `anchor` stands for (a save gave its text back); `stream_doc` is the stream's document
/// that those events are of, where the journal (`doc`) has the editor's id for the file. `on_disk` has the versions of a
/// document whose text was on disk, in the order the hub learned them.
const STEP_6: &str = "\
create table writer_top(writer blob primary key, next integer not null);\
insert into writer_top(writer, next) select id, 1099511627776 from writers;\
create table seq_folded(\
 stream integer not null, writer blob not null, first integer not null, last integer not null, exact integer not null,\
 primary key(stream, writer, exact, first));\
insert into seq_folded(stream, writer, first, last, exact) select stream, writer, 0, seq - 1, 0 from seq_floor \
where seq > 0;\
drop table seq_floor;\
alter table quarantine add column event blob;\
alter table streams add column repo blob;\
drop index streams_branch;\
create unique index streams_branch on streams(repo, branch) where branch is not null;\
create table journal_base(\
 root text not null, doc integer not null, segment integer not null, offset integer not null, hash blob not null,\
 stream integer not null, anchor text, why text, unsaved integer not null, rel text, replaces text,\
 stream_doc integer not null,\
 primary key(root, doc, segment, offset)) without rowid;\
create table unknown(\
 root text not null, doc integer not null, why text not null, primary key(root, doc)) without rowid;\
create table on_disk(\
 stream integer not null, doc integer not null, n integer not null, hash blob not null, version text not null,\
 primary key(stream, doc, n)) without rowid;";

/// The tables, then urdr's general ones: the outbox (the effects a transition causes), the version counter (one more for
/// each commit) and the kept outcomes of `(actor, req)` commands. One chain for the file; the steps' tables are in it too.
fn create() -> String {
    format!(
        "{SCHEMA}\n{STEP_2}\n{STEP_3}\n{STEP_4}\n{STEP_5}\n{STEP_6}\n{}\n{}\n{}",
        urdr::outbox::SCHEMA,
        urdr::version::SCHEMA,
        urdr::req::SCHEMA
    )
}

/// The streams' schema chain: a source store (the events the user and the agents wrote), the number in `meta.schema`. A
/// newer file is never touched.
pub static SCHEMA_CHAIN: urdr::Schema = urdr::Schema {
    file: "streams/streams.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/streams/streams.db"),
    class: urdr::schema::Class::Source,
    base: 1,
    create,
    steps: &[
        urdr::schema::Step {
            to: 2,
            up: urdr::schema::Up::Sql(STEP_2),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 3,
            up: urdr::schema::Up::Sql(STEP_3),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 4,
            up: urdr::schema::Up::Sql(STEP_4),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 5,
            up: urdr::schema::Up::Sql(STEP_5),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 6,
            up: urdr::schema::Up::Sql(STEP_6),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::None,
    // the stream's effects are acknowledged outward: a commit is on the disk when it returns
    commit: Some(urdr::schema::Commit::Durable),
};

inventory::submit!(urdr::schema::Registered(&SCHEMA_CHAIN));
