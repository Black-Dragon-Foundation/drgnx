pub fn tune(c: &rusqlite::Connection) -> (String, i64) {
    c.execute_batch("PRAGMA cache_size = -2000").unwrap();
    let mode: String = c.query_row("  pragma journal_mode", [], |r| r.get(0)).unwrap();
    let n: i64 = c
        .query_row("select count(*) from pragma_table_info('t')", [], |r| r.get(0))
        .unwrap();
    (mode, n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_may_set_one() {
        let _sql = "pragma foreign_keys = on";
    }
}
