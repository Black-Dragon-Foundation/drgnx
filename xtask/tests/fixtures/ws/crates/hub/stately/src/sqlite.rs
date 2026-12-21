use rusqlite::Connection;

pub fn by_use(path: &str) -> Connection {
    Connection::open(path).unwrap()
}

pub fn by_path(path: &str) -> rusqlite::Result<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub fn through_urdr(path: &str) -> urdr::Result<urdr::Connection> {
    urdr::open_readonly(path.as_ref())
}

pub fn through_probe(path: &str) -> urdr::Result<urdr::Connection> {
    urdr::open_probe(path.as_ref())
}
