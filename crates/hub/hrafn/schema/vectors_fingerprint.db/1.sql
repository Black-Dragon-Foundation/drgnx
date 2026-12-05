-- drgnx schema dump: vectors/<fingerprint>.db at 1 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE chunk_vec(key blob primary key, bits integer not null, vec blob not null, scale real not null,
                            last_used integer not null) without rowid;
CREATE INDEX chunk_vec_used on chunk_vec(last_used);
CREATE TABLE path_vec(key blob primary key, bits integer not null, vec blob not null, scale real not null,
                           last_used integer not null) without rowid;
CREATE INDEX path_vec_used on path_vec(last_used);
CREATE TABLE holder(id text primary key, root text not null, live integer not null,
                         last_refresh integer not null);
CREATE TABLE held(holder text not null, kind integer not null, key blob not null,
                       primary key(holder, kind, key)) without rowid;
CREATE INDEX held_key on held(kind, key);
