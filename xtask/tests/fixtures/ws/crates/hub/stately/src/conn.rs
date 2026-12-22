use rusqlite::Connection;
use std::sync::Mutex;

pub struct Holder {
    pub owned: Connection,
    pub locked: Mutex<urdr::Connection>,
    pub borrowed: &'static Connection,
}

static ONE: Mutex<Option<rusqlite::Connection>> = Mutex::new(None);

pub fn hold(c: &Connection) -> usize {
    let held: Connection = Connection::open_in_memory().unwrap();
    let lent: &Connection = c;
    let n: usize = 1;
    drop((held, lent));
    n
}

pub struct Other {
    pub c: other::Connection,
}

#[cfg(test)]
mod tests {
    struct InATest {
        c: rusqlite::Connection,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct ForTests {
    pub c: rusqlite::Connection,
}

#[cfg(feature = "test-support")]
pub enum Sink {
    Inline { c: rusqlite::Connection },
}

#[cfg(any(test, unix))]
pub struct NotOnlyTests {
    pub c: rusqlite::Connection,
}
