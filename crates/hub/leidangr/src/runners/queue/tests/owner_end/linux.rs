//! What only Linux shows: the free pages a load gives back (glibc) and the descriptors that hold `jobs.db`.

use super::*;

// a load reads and packs every ended job, and what it freed goes back to the system once, before the queue works
#[cfg(target_env = "gnu")]
#[test]
fn the_load_of_the_queue_gives_its_free_pages_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let cfg = QueueCfg {
            hub_id: "loaded".into(),
            exec_root: dir.path().to_path_buf(),
            local: LocalRunner::new(b, crate::runners::local::Admission::Fixed(1), dir.path()),
            store: dir.path().join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        };
        let before = draugr::heap::trims();
        let (owner, _rx) = Queue::open(b, cfg).unwrap();
        assert!(draugr::heap::trims() > before, "no trim after the load");
        assert!(owner.end(b).is_some());
    })
    .unwrap();
}

/// The connections that may write `jobs.db` while its urdr store is open: the store thread's owner connection, which
/// writes every row, and its sync thread's, which only checkpoints (store batch 6c). No other one may hold the file.
const STORE_WRITERS: usize = 2;

/// How many open file descriptors of this process hold the file PATH with a write mode: each SQLite connection that may
/// write it holds one.
fn writers_of(b: &saman::Blocking, path: &std::path::Path) -> usize {
    let want = eitri::fs::canonicalize(b, path).unwrap();
    let mut n = 0;
    for fd in eitri::fs::read_dir(b, "/proc/self/fd").unwrap().flatten() {
        if eitri::fs::read_link(b, fd.path()).is_ok_and(|to| to == want) {
            let info = eitri::read_string(
                b,
                // by pid: `eitri` refuses a link in the path, and `/proc/self` is one
                std::path::Path::new(&format!(
                    "/proc/{}/fdinfo/{}",
                    std::process::id(),
                    fd.file_name().display()
                )),
                4096,
            )
            .unwrap_or_default();
            let flags = info
                .lines()
                .find_map(|l| l.strip_prefix("flags:"))
                .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
                .unwrap_or(0);
            // O_WRONLY or O_RDWR
            if flags & 0o3 != 0 {
                n += 1;
            }
        }
    }
    n
}

/// How many rows table TABLE of the `jobs.db` in DIR holds, read on a read-only connection of its own.
fn rows_of(b: &saman::Blocking, dir: &std::path::Path, table: &str) -> i64 {
    let file = urdr::open_store(
        b,
        &urdr::StoreSpec {
            path: dir.join("jobs.db"),
            mode: urdr::Mode::ReadOnly {
                readers: urdr::READERS,
            },
            must_exist: false,
            schema: Some(&crate::jobs_db::SCHEMA),
        },
    )
    .unwrap();
    file.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
        .unwrap()
}

// `jobs.db` has one writing connection, the job store's, at every moment (data-flow design: one writer per file): the
// queue's own rows (the history placement learns from, the graph's events, the disk register's) go through it, and a
// rebuild lets the old connection go before the fresh one opens. Green with the one writer (S3b-2 stage 1).
#[test]
fn jobs_db_has_one_writing_connection() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let (q, mut out) = busy_queue(b, &rt, dir.path());
        assert_eq!(
            writers_of(b, &file),
            STORE_WRITERS,
            "the job store's connections only"
        );
        // a run the queue learns from is kept in `rq_history`, through that connection
        let mut spec = blank_spec("x1");
        spec.command = vec!["make".into(), "check".into()];
        let ran = json!({"verdict": "Pass", "wall_s": 600.0, "cpu_s": 600.0, "mem_peak_mib": 100,
                     "io_mib": 1200, "disturbed": false});
        q.hand(move |_, q, st| q.record_run(st, &spec, "desktop", &ran, 10));
        rt.block_on(q.flush());
        assert_eq!(rows_of(b, dir.path(), "rq_history"), 1, "the run is kept");
        assert_eq!(
            writers_of(b, &file),
            STORE_WRITERS,
            "after a write of the queue's own rows"
        );
        // a panic builds the state again: the old connection ends first, then the fresh one opens
        assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
        assert!(
            reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
            "the owner rebuilt"
        );
        assert_eq!(writers_of(b, &file), STORE_WRITERS, "after a rebuild");
        assert_eq!(
            rows_of(b, dir.path(), "rq_history"),
            1,
            "the rows are the file's"
        );
    })
    .unwrap();
}

// the disk register's decided rows reach `jobs.db` through the job store's connection when the queue flushes
#[test]
fn the_disk_registers_rows_reach_jobs_db_on_a_flush() {
    saman::entry(|b| {
        use forseti::disk::{DiskItem, DiskReport, ItemKind};
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = busy_queue(b, &rt, dir.path());
        let item = DiskItem {
            id: "i1".into(),
            kind: ItemKind::Output,
            owner: "p".into(),
            machine: String::new(),
            bytes: 1 << 30,
            last_used: 900,
            created: 900,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: forseti::JobTrust::Private,
        };
        let report = DiskReport {
            free: 500 << 30,
            total: 1000 << 30,
            ours: 1 << 30,
            quota: None,
            btrfs_unallocated: None,
            classes: vec![],
            items: vec![item],
            fs: vec![],
            ephemeral: false,
            hosted: false,
            ..Default::default()
        };
        q.hand(move |_, _, st| st.disk.report("desktop", &report, 1000));
        rt.block_on(q.flush());
        assert_eq!(
            rows_of(b, dir.path(), "disk_items"),
            1,
            "the report's item is kept"
        );
    })
    .unwrap();
}

// a store whose writer ended holds no connection to its file: the rebuild closes it before it opens the fresh store
#[test]
fn a_closed_store_holds_no_connection_to_its_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.db");
        let mut store = jb::Store::open_writer(b, &file).unwrap();
        assert_eq!(writers_of(b, &file), STORE_WRITERS, "open");
        assert_eq!(
            store.close(b, jb::CLOSE_BOUND),
            urdr::StoreState::Ended(urdr::state::End::Closed),
            "the writer ended in time"
        );
        assert_eq!(writers_of(b, &file), 0, "closed");
    })
    .unwrap();
}
