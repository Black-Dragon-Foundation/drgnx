-- drgnx schema dump: decisions.db at 1 (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)
CREATE TABLE decision(kind text not null, name text not null, body text not null, primary key(kind, name)) without rowid;
