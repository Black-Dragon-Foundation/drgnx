pub fn drain(c: &rusqlite::Connection) {
    c.execute_batch("pragma wal_checkpoint(truncate)").unwrap();
}
