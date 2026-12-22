#[cfg(test)]
mod tests {
    #[test]
    fn the_owner_tests_its_own_lease() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let first = crate::CoordDb::spawn(b, t.path().join("work.db"));
            let refused = crate::CoordDb::spawn(b, t.path().join("work.db"));
            drop((first, refused));
        })
        .unwrap();
    }
}
