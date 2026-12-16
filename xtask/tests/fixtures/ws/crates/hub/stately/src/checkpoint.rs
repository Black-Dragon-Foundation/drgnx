pub fn drain(c: &rusqlite::Connection) {
    c.execute_batch("pragma wal_checkpoint(truncate)").unwrap();
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_may_name_it() {
        let _sql = "pragma wal_checkpoint(truncate)";
    }
}
