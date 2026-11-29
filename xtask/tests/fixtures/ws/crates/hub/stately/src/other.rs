use rusqlite::Connection;

pub fn bad(conn: &Connection, sql: &str) {
    conn.execute("delete from job where id = 1", []).unwrap();
    conn.execute("insert into mystery (x) values (1)", []).unwrap();
    conn.execute(sql, []).unwrap();
    conn.execute("select 1", []).unwrap();
    let _db = "state/runtime.db";
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_may_write_its_scratch_tables() {
        let _sql = "insert into scratch (x) values (1)";
    }
}
