//! The code store's schema: one chain for `urdr::schema`, at [`SCHEMA_VERSION`].
//!
//! `urdr` owns the `meta(key, value)` table and its `schema` row; the store's own facts (`chunker_version`,
//! `built_from`, `instruction:<model>:<scope>`, the corpus mean, the epoch and the instance) live in the same table.
//!
//! The store is derived: a store of another version is rebuilt from the tree with no backup (`urdr::schema`). Everything
//! in it is derived from the checkout (the vectors live in the machine-wide cache, `cache::VectorCache`, keyed by
//! content).

/// The schema's version. Bump it with every change to [`SCHEMA`], with a step in [`SCHEMA_CHAIN`] or a new base there: a store
/// that no step reaches is rebuilt.
/// 10: Hrafn h6 (the snapshot owner and the one admission): `file.parsed`, `tree.why`, the `instance` meta row.
/// 11: Hrafn h7 (the sparse n-gram index): `ngram_seg`, `ngram_blob`, `ngram_post`; its weight table is
/// [`crate::ngram::WEIGHTS_VERSION`], so a new table moves this version too.
/// 12: Hrafn h7b (parse rows keyed by blob): `chunk`, `symbol` and `ref` carry `parse` and no path; `file.parse`; the
/// FTS has no `path` column.
/// 13: Hrafn speed (the exact-search speed design, `docs/develop/hrafn-index.md`): `ngram_post` is keyed `(gram, seg)` and
/// carries its count `n`, `wild` is a gram (`-1`), `ngram_blob` has no `wild` column, `ngram_seg` has a state, a blob
/// count and a merge's cursor; `file` carries the save's `seq`, the parse still `owed` and the file's status
/// (`dev`, `ino`, `stat_size`, `mtime_ns`, `ctime_ns`, `stat_at`).
/// 14: `gone(path, seq)`: the save sequence of a path a save found deleted, so an older save of it that arrives later is
/// refused (the row, and its `seq`, went with the file).
/// 15: the view stamp (`stamp.rs`): `tree.index_stat`, the status of the worktree's index file its rows were made at, read
/// again at every query beside `tree.head`.
/// 16: `tree.state` is `seeding` or `seeded` alone: what the watcher missed is not a fact of the store (a restart begins
/// with a doubt of every tree). `unreadable`: the files that are there and cannot be read (`unread.rs`).
/// 17: `file_owed`: a question reads the files that wait for their parse from an index of them alone.
/// 18: `ngram_fresh`: the grams of a new blob of a small write are one row until enough are there for a segment.
pub const SCHEMA_VERSION: u32 = 18;

/// The oldest version that a step brings up to date; an older store is made again.
const BASE: u32 = 16;

const STEP_17: &str = "create index file_owed on file(tree, path) where owed = 1;";

const STEP_18: &str =
    "create table ngram_fresh(id integer primary key, wild integer not null, grams blob not null);";

/// The folder of the projects' stores under the hub's state: `<state>/code/<id>.db`.
pub const CODE_DIR: &str = "code";

/// The file of a scratch store (an evaluation's own state) in its folder.
pub const SCRATCH_DB: &str = "code.db";

/// The one door to the code stores' files: where a project's store lives, which ones exist, and opening them.
impl crate::CodeStore {
    /// `<state>/code/<id>.db`: where project ID's store is.
    pub fn path_of(state: &std::path::Path, id: &str) -> std::path::PathBuf {
        state.join(CODE_DIR).join(format!("{id}.db"))
    }

    /// Project ID's store under STATE (made, with its folder, when there is none), its passes chunking with the set
    /// PARSERS holds.
    pub fn open_project(
        b: &saman::Blocking,
        state: &std::path::Path,
        id: &str,
        parsers: std::sync::Arc<crate::chunk::Parsers>,
    ) -> Result<crate::CodeStore, crate::StoreError> {
        crate::CodeStore::open_project_in(b, state, id, parsers, &urdr::disk::Disks::default())
    }

    /// [`CodeStore::open_project`] on DISKS ([`CodeStore::open_in`]).
    pub fn open_project_in(
        b: &saman::Blocking,
        state: &std::path::Path,
        id: &str,
        parsers: std::sync::Arc<crate::chunk::Parsers>,
        disks: &urdr::disk::Disks,
    ) -> Result<crate::CodeStore, crate::StoreError> {
        let path = crate::CodeStore::path_of(state, id);
        if let Some(dir) = path.parent() {
            eitri::fs::create_dir_all(b, dir).map_err(crate::StoreError::Io)?;
        }
        crate::CodeStore::open_in(b, &path, parsers, disks)
    }

    /// The ids (file stems) of the projects' stores under STATE, sorted.
    pub fn projects(b: &saman::Blocking, state: &std::path::Path) -> Vec<String> {
        let Ok(rd) = eitri::fs::read_dir(b, state.join(CODE_DIR)) else {
            return Vec::new();
        };
        let mut out: Vec<String> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "db"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        out.sort();
        out
    }

    /// The store in the scratch folder DIR (an evaluation's own state, not a project's): `DIR/code.db`.
    pub fn open_scratch(
        b: &saman::Blocking,
        dir: &std::path::Path,
        parsers: std::sync::Arc<crate::chunk::Parsers>,
    ) -> Result<crate::CodeStore, crate::StoreError> {
        crate::CodeStore::open_with(b, &dir.join(SCRATCH_DB), parsers)
    }
}

/// SQL for a new random (version 4) UUID, lower-case hex in its 8-4-4-4-12 groups.
macro_rules! new_instance {
    () => {
        "lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' || substr(hex(randomblob(2)), 2) || '-'
          || substr('89ab', 1 + (abs(random()) % 4), 1) || substr(hex(randomblob(2)), 2) || '-' || hex(randomblob(6)))"
    };
}
pub(crate) use new_instance;

/// The schema.
///
/// - **Views over shared content** (H16 overlay design §3, §9). `tree` registers the worktrees; `file` is the only
///   per-tree table (`tree = 0` is the base), and a NULL `blob` in a tree's row marks a path the tree does not have (a
///   tombstone). Chunks, symbols and references are keyed by the content's `parse` key, the file's blob with the two
///   things of its path the parse reads, its language and its no-embed flag (`FileRow::parse_key`), so a path and a
///   branch that hold the same blob share one set of rows and an unchanged blob is never parsed again. The rows go
///   when the last `file` row naming the key goes (the reference sweep, `snapshot::sweep`). A path is the `file` row's.
/// - `file.parsed`: 0 for a file listed for the exact modes alone (`files::Listed::parsed`): it has a row and no
///   chunks, symbols or references. `file.edit_at`: when an edit's pass wrote the base row.
/// - `tree.state`: whether the tree's rows are made (`tree::TreeStage`); `tree.why`: why a tree is `seeding`.
/// - `chunk_fts` is contentless (`contentless_delete=1`, SQLite 3.43 or later) with rowid = `chunk.id`, so a chunk's
///   text is stored once, in `chunk.embed_text`. FTS5 has one tokenizer per table, so the symbol column is encoded
///   (see [`encode_symbol`]). Triggers keep `symbol_fts` with `symbol`, and take a chunk's FTS row and symbols with it.
/// - `chunk_embed` serves the lag's counts on the index alone; `symbol_name_nc` the symbol-name prefix, which `like`
///   matches without regard to case; `ref_name` carries the count, so a name's usages rank on the index alone.
/// - `path_key` names each base path's key (a directory's ends in `/`), which tier 1 keeps with the file rows.
/// - `ngram_seg`, `ngram_blob` and `ngram_post` are the sparse n-gram index (`ngram`): immutable segments of
///   delta-encoded blob ids per gram (with their count `n`; `wild` blobs are the gram `-1`), written by the one writer in
///   the transaction that writes the files' rows. A segment is `building` (a merge's, read by no query), `live` or
///   `dropped` (merged away, its rows deleted in later chunks); `meta` `ngram_total` is the writer's count of indexed blobs.
/// - `ngram_fresh`: the new blobs that are in no segment yet (`ngram_blob.seg` 0), each one row with all its grams, so a
///   save writes a few rows whatever its count of grams. A plan reads each of them; the merger writes them as a segment.
/// - `file.seq`: the watcher's sequence of the save the row holds (a pass keeps it); `file.owed`: the row is a save's and
///   its chunks, symbols and references come with the next pass; `dev`, `ino`, `stat_size`, `mtime_ns`, `ctime_ns` and
///   `stat_at` are the file's status when the row's bytes were read and when (git's racy-clean rule, `exact.rs`).
/// - `unreadable`: a tree's files that are there and cannot be read, since when and why (`unread::Unread`), with the
///   status that a refused file had (`unread::Status`) and the sequence of the save that found it (0: a pass did). Their
///   `file` rows keep the text of the last read.
/// - `dirty` and `key_state` are tier 1's (`state.rs`): the paths changed on disk and not yet written, and the keys a
///   source refused alone, per fingerprint.
/// - `meta` `instance`: a UUID made with the store and again when it is rebuilt (`Change::Reset`), so a reader's
///   `(store, instance, epoch)` cursor can tell a rebuilt store from one that moved on.
const SCHEMA: &str = concat!(
    "
create table tree(
  id integer primary key check (id > 0),
  key text not null unique,
  root text not null,
  git_dir text not null,
  branch text,
  head text,
  seeded_from text,
  door text not null check (door in ('cli', 'gix')),
  state text not null default 'seeding' check (state in ('seeding', 'seeded')),
  last_used integer not null default 0,
  why text,
  index_stat text
);

create table file(
  tree integer not null default 0,
  path text not null,
  blob text,
  class text not null default '',
  lang text not null default '',
  generated integer not null default 0,
  size integer not null default 0,
  indexed_at integer not null default 0,
  edit_at integer,
  parsed integer not null default 1,
  parse text,
  seq integer not null default 0,
  owed integer not null default 0,
  dev integer,
  ino integer,
  stat_size integer,
  mtime_ns integer,
  ctime_ns integer,
  stat_at integer,
  primary key(tree, path),
  check (blob is not null or tree > 0)
) without rowid;
create index file_blob on file(blob);
create index file_parse on file(parse);
create index file_owed on file(tree, path) where owed = 1;

create table chunk(
  id integer primary key,
  start integer not null,
  end integer not null,
  line_start integer not null,
  line_end integer not null,
  symbol text,
  key blob not null,
  embed integer not null default 1,
  embed_text text not null,
  parse text not null
);
create index chunk_key on chunk(key);
create index chunk_parse on chunk(parse, embed, key);
create index chunk_embed on chunk(embed, key, parse);

create virtual table chunk_fts using fts5(
  symbols, doc, body,
  content = '', contentless_delete = 1
);

create table symbol(
  id integer primary key,
  name text not null,
  kind text not null,
  parse text not null,
  start integer not null,
  end integer not null,
  chunk integer not null,
  definer text not null,
  doc1 text,
  line_start integer not null default 0,
  line_end integer not null default 0,
  sig text not null default ''
);
create index symbol_name on symbol(name);
create index symbol_name_nc on symbol(name collate nocase);
create index symbol_chunk on symbol(chunk);
create index symbol_parse on symbol(parse);

create virtual table symbol_fts using fts5(
  name,
  content = '', contentless_delete = 1, tokenize = 'trigram'
);

create trigger symbol_ai after insert on symbol begin
  insert into symbol_fts(rowid, name) values (new.id, new.name);
end;
create trigger symbol_ad after delete on symbol begin
  delete from symbol_fts where rowid = old.id;
end;
create trigger chunk_ad after delete on chunk begin
  delete from chunk_fts where rowid = old.id;
  delete from symbol where chunk = old.id;
end;

create table ref(
  parse text not null,
  name text not null,
  n integer not null,
  lines text not null,
  primary key(parse, name)
) without rowid;
create index ref_name on ref(name, parse, n);

create table path_key(
  path text primary key,
  key blob not null
) without rowid;
create index path_key_key on path_key(key);

create table ngram_seg(
  id integer primary key,
  state text not null default 'live' check (state in ('building', 'live', 'dropped')),
  blobs integer not null default 0,
  cursor integer,
  merging integer
);

create table ngram_blob(
  id integer primary key autoincrement,
  blob text not null unique,
  seg integer not null
);
create index ngram_blob_seg on ngram_blob(seg);

create table ngram_post(
  gram integer not null,
  seg integer not null,
  n integer not null,
  ids blob not null,
  primary key(gram, seg)
) without rowid;
create index ngram_post_seg on ngram_post(seg, gram);

create table ngram_fresh(
  id integer primary key,
  wild integer not null,
  grams blob not null
);

create table gone(
  path text primary key,
  seq integer not null
) without rowid;

create table unreadable(
  tree integer not null,
  path text not null,
  since integer not null,
  why text not null,
  status text,
  seq integer not null default 0,
  primary key(tree, path)
) without rowid;

create table dirty(
  path text primary key,
  cause text not null,
  at integer not null,
  seq integer not null
) without rowid;

create table key_state(
  fp text not null,
  kind integer not null,
  key blob not null,
  reason text not null,
  attempts integer not null,
  next_try integer,
  primary key(fp, kind, key)
) without rowid;

insert or replace into meta(key, value) values ('instance', ",
    new_instance!(),
    ");
"
);

fn create() -> String {
    SCHEMA.to_string()
}

/// The code index's schema chain: derived (rebuilt from the tree, no backup), base `BASE`, the number in `meta.schema`. The
/// next change adds a step here, or moves the base up.
pub static SCHEMA_CHAIN: urdr::Schema = urdr::Schema {
    file: "code.db",
    place: urdr::schema::Place::Pattern(urdr::schema::Root::State, "code/*.db"),
    class: urdr::schema::Class::Derived,
    base: BASE,
    create,
    steps: &[
        urdr::schema::Step {
            to: 17,
            up: urdr::schema::Up::Sql(STEP_17),
            foreign_keys_off: false,
        },
        urdr::schema::Step {
            to: 18,
            up: urdr::schema::Up::Sql(STEP_18),
            foreign_keys_off: false,
        },
    ],
    refill: urdr::schema::Refill::OwnerPass,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA_CHAIN));

/// A Lisp symbol made one `unicode61` token. `unicode61` splits on every character that is not a letter, a number or
/// a private-use character (category Co), so `drgnx-timer--fire` would be three tokens. Each ASCII punctuation
/// character is mapped to the private-use character U+E000 plus its code, which is a token character by default.
/// The same function runs on write and on query, so a whole name matches the whole name, and `body`, which is not
/// encoded, still splits it.
pub fn encode_symbol(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_punctuation() {
                char::from_u32(0xE000 + c as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}
