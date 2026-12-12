//! The writer of the store `jobs`: its statements are the writer's own, dynamic ones included.

use rusqlite::Connection;

pub fn put(conn: &Connection, n: u32) {
    conn.execute("insert into job (id) values (?1)", [n]).unwrap();
    conn.execute(&format!("update job set n = {n}"), []).unwrap();
}

/// The owner names its own folder.
pub fn folder(state: &std::path::Path) -> std::path::PathBuf {
    state.join("jobsdir")
}
