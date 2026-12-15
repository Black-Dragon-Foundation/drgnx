use rusqlite::Connection;

/// The owner of the `store` row writes a table of a store from a file that is not its writer: still a finding.
pub fn outside(conn: &Connection) {
    conn.execute("delete from job where id = 1", []).unwrap();
}

/// The owner is the crate that opens: `no-sqlite-open` skips it.
pub fn opens(path: &str) -> Connection {
    Connection::open(path).unwrap()
}
