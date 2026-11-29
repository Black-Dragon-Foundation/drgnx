//! The schema of the store `jobs`.

use rusqlite::Connection;

pub fn create(conn: &Connection) {
    conn.execute_batch("create table job (id integer, n integer); create index job_n on job (n)")
        .unwrap();
}
