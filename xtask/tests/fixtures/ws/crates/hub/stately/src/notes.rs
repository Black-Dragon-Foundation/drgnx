//! The writer of the store `notes`, which shares `runtime.db` with `jobs`: its owner may name the shared file.

use rusqlite::Connection;

pub fn put(conn: &Connection, n: u32) {
    conn.execute("insert into note (id) values (?1)", [n]).unwrap();
    let _db = "state/runtime.db";
}
