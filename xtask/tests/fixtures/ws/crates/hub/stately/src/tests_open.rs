//! A file that is test code as a whole (its name starts with `tests_`).
fn opens_itself(path: &str) {
    let _c = rusqlite::Connection::open(path).unwrap();
}

fn opens_through_urdr(path: &str) {
    let _c = urdr::open_readonly(path.as_ref());
}
