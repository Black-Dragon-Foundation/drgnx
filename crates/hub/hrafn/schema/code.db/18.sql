-- drgnx schema dump: code.db at 18 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE tree(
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
CREATE TABLE file(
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
CREATE INDEX file_blob on file(blob);
CREATE INDEX file_parse on file(parse);
CREATE INDEX file_owed on file(tree, path) where owed = 1;
CREATE TABLE chunk(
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
CREATE INDEX chunk_key on chunk(key);
CREATE INDEX chunk_parse on chunk(parse, embed, key);
CREATE INDEX chunk_embed on chunk(embed, key, parse);
CREATE VIRTUAL TABLE chunk_fts using fts5(
  symbols, doc, body,
  content = '', contentless_delete = 1
);
CREATE TABLE symbol(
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
CREATE INDEX symbol_name on symbol(name);
CREATE INDEX symbol_name_nc on symbol(name collate nocase);
CREATE INDEX symbol_chunk on symbol(chunk);
CREATE INDEX symbol_parse on symbol(parse);
CREATE VIRTUAL TABLE symbol_fts using fts5(
  name,
  content = '', contentless_delete = 1, tokenize = 'trigram'
);
CREATE TRIGGER symbol_ai after insert on symbol begin
  insert into symbol_fts(rowid, name) values (new.id, new.name);
end;
CREATE TRIGGER symbol_ad after delete on symbol begin
  delete from symbol_fts where rowid = old.id;
end;
CREATE TRIGGER chunk_ad after delete on chunk begin
  delete from chunk_fts where rowid = old.id;
  delete from symbol where chunk = old.id;
end;
CREATE TABLE ref(
  parse text not null,
  name text not null,
  n integer not null,
  lines text not null,
  primary key(parse, name)
) without rowid;
CREATE INDEX ref_name on ref(name, parse, n);
CREATE TABLE path_key(
  path text primary key,
  key blob not null
) without rowid;
CREATE INDEX path_key_key on path_key(key);
CREATE TABLE ngram_seg(
  id integer primary key,
  state text not null default 'live' check (state in ('building', 'live', 'dropped')),
  blobs integer not null default 0,
  cursor integer,
  merging integer
);
CREATE TABLE ngram_blob(
  id integer primary key autoincrement,
  blob text not null unique,
  seg integer not null
);
CREATE INDEX ngram_blob_seg on ngram_blob(seg);
CREATE TABLE ngram_post(
  gram integer not null,
  seg integer not null,
  n integer not null,
  ids blob not null,
  primary key(gram, seg)
) without rowid;
CREATE INDEX ngram_post_seg on ngram_post(seg, gram);
CREATE TABLE ngram_fresh(
  id integer primary key,
  wild integer not null,
  grams blob not null
);
CREATE TABLE gone(
  path text primary key,
  seq integer not null
) without rowid;
CREATE TABLE unreadable(
  tree integer not null,
  path text not null,
  since integer not null,
  why text not null,
  status text,
  seq integer not null default 0,
  primary key(tree, path)
) without rowid;
CREATE TABLE dirty(
  path text primary key,
  cause text not null,
  at integer not null,
  seq integer not null
) without rowid;
CREATE TABLE key_state(
  fp text not null,
  kind integer not null,
  key blob not null,
  reason text not null,
  attempts integer not null,
  next_try integer,
  primary key(fp, kind, key)
) without rowid;
