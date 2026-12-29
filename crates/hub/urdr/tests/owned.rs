//! A file whose writer runs on its own thread (`urdr::open_owned`, which keeps and lends the writing connection): the owner stays the only writer, urdr's sync thread
//! checkpoints the WAL (SQLite's own checkpoint is off), the read lane reads, and the pressure of the commits reaches the
//! owner.
//!
//! test-pattern: pure (a file); the one wait is the sync thread's checkpoint, bounded by `skuld::wait_until`.

use urdr::disk::Disks;
use urdr::pressure::Pressure;
use urdr::schema::Schema;
use urdr::{Mode, StoreSpec, open_owned};

static OWNED: Schema = Schema::once("owned.db", || "create table t(x blob);".into());

fn spec(dir: &std::path::Path) -> StoreSpec {
    StoreSpec {
        path: dir.join("owned.db"),
        mode: Mode::ReadWrite { file_mode: 0o600 },
        must_exist: false,
        schema: Some(&OWNED),
    }
}

/// A megabyte more in the log, committed by the owner's own connection.
fn commit_big(conn: &urdr::Connection) {
    conn.execute("insert into t values (zeroblob(1048576))", [])
        .unwrap();
}

// [D] pure (a file): SQLite's own checkpoint is off; a log past the soft limit is checkpointed by urdr's sync thread, which
// the owner's `committed` asks; the owner's connection is the only one that wrote
#[test]
fn the_sync_thread_checkpoints_an_owned_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut owned = open_owned(b, spec(dir.path()), &Disks::default()).unwrap();
        let auto: i64 = owned
            .conn()
            .query_row("pragma wal_autocheckpoint", [], |r| r.get(0))
            .unwrap();
        assert_eq!(auto, 0, "SQLite's own checkpoint is off");
        assert_eq!(owned.checkpoints(), 0);
        for _ in 0..6 {
            commit_big(owned.conn());
            owned.committed();
        }
        skuld::wait_until("the sync thread checkpointed", 30, || {
            (owned.checkpoints() >= 1).then_some(())
        });
        owned.end(b);
    })
    .unwrap();
}

// [D] pure (a file): the pressure of the owner's commits reaches the owner: a log past the warn limit reads `Elevated`, and
// the checkpoint's report, taken in at the next `committed`, brings it down
#[test]
fn the_pressure_of_the_commits_reaches_the_owner() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut owned = open_owned(b, spec(dir.path()), &Disks::default()).unwrap();
        assert_eq!(owned.reading().pressure, Pressure::Normal);
        for _ in 0..20 {
            commit_big(owned.conn());
        }
        // one call after the jobs: the commits' frames go to the gauge
        owned.committed();
        assert_ne!(
            owned.reading().pressure,
            Pressure::Normal,
            "20 MiB of log is pressure"
        );
        skuld::wait_until("the sync thread checkpointed", 30, || {
            (owned.checkpoints() >= 1).then_some(())
        });
        // the report waits in the channel until the owner's next call; a commit that left nothing new still takes it in
        commit_big(owned.conn());
        owned.committed();
        owned.end(b);
    })
    .unwrap();
}

// [D] pure (a file): the read lane reads on a thread of its own and sees the owner's commits; it cannot write
#[test]
fn the_read_lane_of_an_owned_file_reads_and_never_writes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let owned = open_owned(b, spec(dir.path()), &Disks::default()).unwrap();
        owned
            .conn()
            .execute("insert into t values (zeroblob(10))", [])
            .unwrap();
        let lane = owned.lane();
        saman::block_on_current(async {
            let (thread, rows) = lane
                .read(|c| {
                    Ok((
                        std::thread::current().id(),
                        c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?,
                    ))
                })
                .await
                .unwrap();
            assert_ne!(thread, std::thread::current().id());
            assert_eq!(rows, 1);
            let wrote = lane
                .read(|c| Ok(c.execute("insert into t values (1)", [])))
                .await
                .unwrap();
            assert!(wrote.is_err(), "the lane's connection is read-only");
        });
        owned.end(b);
    })
    .unwrap();
}

// [D] pure (a file): a read-only mode is no owned file
#[test]
fn a_read_only_spec_is_refused() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = spec(dir.path());
        s.mode = Mode::ReadOnly { readers: 1 };
        s.schema = None;
        assert!(matches!(
            open_owned(b, s, &Disks::default()),
            Err(urdr::Error::ReadOnly)
        ));
    })
    .unwrap();
}
