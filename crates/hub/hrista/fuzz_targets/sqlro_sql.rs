//! Arbitrary SQL through `graph/sql`'s runner on a WAL store with rows and a pending WAL. Never a write and never a
//! checkpoint (the database file and the WAL are byte for byte as they were), and an answer within the deadline plus
//! 100 ms.
#![no_main]

use std::cell::RefCell;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use stund::Instant;
use urdr::Connection;
use urdr::graph::ReadPool;
use urdr::graph::schema::GRAPH_DDL;
use urdr::graph::sqlro;

const DEADLINE: Duration = Duration::from_millis(50);
const SLACK: Duration = Duration::from_millis(100);

struct World {
    rt: saman::Executor,
    pool: ReadPool,
    db: PathBuf,
    wal: PathBuf,
    before: (Vec<u8>, Vec<u8>),
    /// Keeps the file's WAL from being checkpointed and removed when the last connection closes.
    _writer: Connection,
}

/// The bytes of the file P (a fuzz run is no runtime's thread: it takes a token of its own).
fn read_file(p: &PathBuf) -> std::io::Result<Vec<u8>> {
    saman::entry(|b| eitri::fs::read(b, p)).unwrap()
}

fn world() -> World {
    let dir = std::env::temp_dir().join(format!("drgnx-fuzz-sql-{}", std::process::id()));
    saman::entry(|b| eitri::fs::create_dir_all(b, &dir))
        .unwrap()
        .unwrap();
    let db = dir.join("work.db");
    let wal = dir.join("work.db-wal");
    let writer = urdr::open_fixture(&db).unwrap();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer.execute_batch(GRAPH_DDL).unwrap();
    writer
        .execute_batch(
            "insert into entity (n, id, kind, origin, ver, created_tx, updated_tx)
             with recursive c(i) as (select 1 union all select i + 1 from c where i < 2000)
             select i, 'note:' || i, 'note', 'recorded', 1, 1, 1 from c;",
        )
        .unwrap();
    let read = |p: &PathBuf| read_file(p).unwrap_or_default();
    World {
        rt: saman::Executor::new(1).unwrap(),
        pool: ReadPool::open(&db, 1),
        before: (read(&db), read(&wal)),
        db,
        wal,
        _writer: writer,
    }
}

thread_local! {
    static WORLD: RefCell<World> = RefCell::new(world());
}

fuzz_target!(|data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    WORLD.with(|w| {
        let w = w.borrow();
        let start = Instant::now();
        // a refusal is an answer: only a panic, a stall or a changed file is a failure
        let answer =
            w.rt.block_on(sqlro::run(&w.pool, sql.to_owned(), vec![], DEADLINE, 100));
        if let Err(refusal) = black_box(answer) {
            black_box(refusal);
        }
        let took = start.elapsed();
        assert!(took <= DEADLINE + SLACK, "{took:?} for {sql:?}");
        assert!(
            read_file(&w.db).unwrap() == w.before.0,
            "the database file changed: {sql:?}"
        );
        assert!(
            read_file(&w.wal).unwrap_or_default() == w.before.1,
            "the WAL changed: {sql:?}"
        );
    });
});
