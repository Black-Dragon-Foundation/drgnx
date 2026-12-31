-- drgnx schema dump: history/<id>.db at 6 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE tip(name text primary key, sha text not null) without rowid;
CREATE TABLE commits(sha text primary key, parents text not null, time integer not null,
                          author text not null, subject text not null, body text not null,
                          merge integer not null, cut integer not null, msg_key blob not null,
                          gone_since integer) without rowid;
CREATE INDEX commits_time on commits(time);
CREATE TABLE files(sha text not null, ord integer not null, path text not null, old_path text,
                        status text not null, treat integer not null, primary key(sha, ord)) without rowid;
CREATE INDEX files_path on files(path);
CREATE INDEX files_old on files(old_path) where old_path is not null;
CREATE TABLE hunks(id integer primary key, sha text not null, ord integer not null, path text not null,
                        line_start integer not null, line_end integer not null, text text not null, key blob);
CREATE INDEX hunks_sha on hunks(sha);
CREATE INDEX hunks_key on hunks(key) where key is not null;
CREATE TABLE syms(sha text not null, path text not null, name text not null, change text not null,
                       primary key(sha, path, name)) without rowid;
CREATE INDEX syms_name on syms(name);
CREATE VIRTUAL TABLE fts using fts5(text, sha unindexed, hunk unindexed);
CREATE TABLE key_state(fp text not null, kind integer not null, key blob not null, reason text not null,
                            attempts integer not null, next_try integer, primary key(fp, kind, key)) without rowid;
