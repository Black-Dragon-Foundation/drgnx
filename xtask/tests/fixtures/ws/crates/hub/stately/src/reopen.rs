use norn::store::CoordDb;

pub fn product_opens_twice(b: &saman::Blocking, dir: &std::path::Path) {
    let first = CoordDb::spawn(b, dir.join("work.db"));
    drop(first);
    let again = CoordDb::spawn(b, dir.join("work.db"));
    drop(again);
}

#[cfg(test)]
mod tests {
    use norn::store::CoordDb;

    fn registry(b: &saman::Blocking, dir: &std::path::Path) -> CoordDb {
        CoordDb::spawn(b, dir.join("work.db"))
    }

    fn opened_and_ended(b: &saman::Blocking, dir: &std::path::Path) {
        let db = CoordDb::spawn(b, dir.join("work.db"));
        db.end(b);
    }

    #[test]
    fn dropped_then_opened() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let first = CoordDb::spawn(b, t.path().join("work.db"));
            drop(first);
            let again = CoordDb::spawn(b, &t.path().join("work.db"));
            drop(again);
        })
        .unwrap();
    }

    #[test]
    fn dropped_then_opened_through_a_helper() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let p = registry(b, t.path());
            drop(p);
            let p = registry(b, t.path());
            drop(p);
        })
        .unwrap();
    }

    #[test]
    fn ended_then_opened() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let first = CoordDb::spawn(b, t.path().join("work.db"));
            first.end(b);
            let again = CoordDb::spawn(b, t.path().join("work.db"));
            again.end(b);
        })
        .unwrap();
    }

    #[test]
    fn two_files() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let one = CoordDb::spawn(b, t.path().join("one.db"));
            let two = CoordDb::spawn(b, t.path().join("two.db"));
            drop((one, two));
        })
        .unwrap();
    }

    #[test]
    fn a_helper_that_ends_its_store() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            opened_and_ended(b, t.path());
            opened_and_ended(b, t.path());
        })
        .unwrap();
    }

    fn stop(db: CoordDb, b: &saman::Blocking) {
        db.end(b);
    }

    #[test]
    fn ended_through_an_end_helper_then_opened() {
        let t = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let first = registry(b, t.path());
            stop(first, b);
            let again = registry(b, t.path());
            super::end_test(again);
            let last = registry(b, t.path());
            last.end_now();
            let after = registry(b, t.path());
            drop(after);
        })
        .unwrap();
    }
}
