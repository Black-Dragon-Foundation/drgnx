#[cfg(test)]
mod tests {
    #[test]
    fn a_test_opens_a_scratch_database_itself() {
        let _c = rusqlite::Connection::open_in_memory().unwrap();
    }

    #[test]
    fn a_test_opens_through_urdr() {
        let _c = urdr::open_readonly("a".as_ref());
    }
}
