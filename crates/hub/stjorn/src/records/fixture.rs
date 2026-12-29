//! The records' fixture: an org folder of saga's fixture files, a work db and the records' bindings (for stjorn's
//! tests and ratatoskr's, which build a hub front).

use super::*;

pub const FILES: [(&str, &str); 5] = [
    (
        "docs/plans/drgnx/p.md",
        include_str!("../../../saga/tests/fixtures/plan-h2.md"),
    ),
    (
        "docs/plans/drgnx/p.ledger.md",
        include_str!("../../../saga/tests/fixtures/ledger-a.md"),
    ),
    (
        "DEFERRED.md",
        include_str!("../../../saga/tests/fixtures/deferred-a.md"),
    ),
    (
        "BUILD-BOARD.md",
        include_str!("../../../saga/tests/fixtures/board-a.md"),
    ),
    (
        "board.org",
        include_str!("../../../saga/tests/fixtures/board-a.org"),
    ),
];

pub struct Fix {
    pub _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub hub: PathBuf,
    pub db: CoordDb,
    pub mirrors: Mirrors,
    pub deny: SharedDeny,
    /// The settings the records read `records.adopt` from, over `<dir>/config`.
    pub settings: Arc<hattr::Settings>,
    pub _store: urdr::Store,
    /// The tree of the owners of the records' and settings' turns ([`Fix::start`]): the fixture's own and strict; the drop
    /// of the mirrors and of the settings asks their owners to end, so the fixture is dropped with none left live. It is
    /// the last field: it drops after them.
    pub owners: saman::tree::Tree,
}

/// Shows whether the runtime goes on while the file steps of a render are held.  Meant for a test on a runtime of
/// one thread: a task there ticks only while no other task keeps the thread, so ticks that go on during the hold show
/// that the file steps are not on it.  The hold waits at the first file step only, and its bound (10 s) is a bound on
/// a failure.
pub struct Probe {
    stop: Arc<std::sync::atomic::AtomicBool>,
    advanced: Arc<std::sync::atomic::AtomicBool>,
    ticker: saman::Task<()>,
}

impl Probe {
    pub fn start(lane: &crate::records::mirror::MirrorLane) -> Probe {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let ticks = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let advanced = Arc::new(AtomicBool::new(false));
        let waited = Arc::new(AtomicBool::new(false));
        let ticker = saman::spawn("test-records-ticker", {
            let (ticks, stop) = (ticks.clone(), stop.clone());
            async move {
                while !stop.load(Ordering::Acquire) {
                    ticks.fetch_add(1, Ordering::AcqRel);
                    tokio::task::yield_now().await;
                }
            }
        });
        let seen = advanced.clone();
        crate::records::mirror::hold_files(lane, move || {
            if waited.swap(true, Ordering::AcqRel) {
                return;
            }
            let at = ticks.load(Ordering::Acquire);
            let began = stund::real::instant();
            while began.elapsed() < std::time::Duration::from_secs(10) {
                if ticks.load(Ordering::Acquire) >= at + 3 {
                    seen.store(true, Ordering::Release);
                    return;
                }
                std::thread::park_timeout(std::time::Duration::from_millis(2));
            }
        });
        Probe {
            stop,
            advanced,
            ticker,
        }
    }

    /// Whether the runtime's tasks went on during the hold.
    pub async fn ended(self) -> bool {
        use std::sync::atomic::Ordering;
        self.stop.store(true, Ordering::Release);
        self.ticker.await.unwrap();
        self.advanced.load(Ordering::Acquire)
    }
}

pub fn fix(b: &saman::Blocking) -> Fix {
    fix_on(b, None)
}

/// [`fix`] with work.db's store on DISKS (none: a private one), for a test that holds its disk.
pub fn fix_on(b: &saman::Blocking, disks: Option<urdr::disk::Disks>) -> Fix {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("org");
    for (rel, text) in FILES {
        let p = root.join(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, p, text).unwrap();
    }
    let db = CoordDb::spawn_with(
        b,
        dir.path().join(urdr::graph::WORK_DB),
        urdr::graph::WriterOpts {
            disks,
            ..urdr::graph::WriterOpts::default()
        },
    );
    let config = dir.path().join("config");
    eitri::fs::create_dir_all(b, &config).unwrap();
    let (_store, runtime) = vitni::runtime_db::open(b, dir.path()).unwrap();
    let settings = Arc::new(hattr::Settings::new());
    settings.bind_projects(norn::project::Door::new(db.clone()));
    settings.open(config.clone(), runtime);
    let mirrors = Mirrors::default();
    mirrors.bind_settings(settings.clone());
    Fix {
        hub: dir.path().join("hub"),
        root,
        db,
        mirrors,
        deny: SharedDeny::load(b, &dir.path().join("home"), &config),
        settings,
        _store,
        _dir: dir,
        owners: saman::tree::Tree::strict("records-fixture", saman::tree::Mode::Together),
    }
}

/// [`fix`] for an async test: the files and the stores are made on a blocking thread, and the owners of the turns start
/// on the test's runtime.
pub async fn fixed() -> Fix {
    let f = crate::clock::blocking(fix).await.unwrap();
    f.start();
    f
}

impl Fix {
    /// The owners of the records' reads and mirror moves and of the settings' turns start, on the runtime the caller runs
    /// in, before the first request: [`fixed`] does it; a test that builds the fixture with [`fix`] does it itself.
    pub fn start(&self) {
        self.mirrors.start(&self.owners, self.deny.clone());
        self.settings.start_turns(&self.owners);
    }

    pub async fn import(&self, only: Option<RecordKind>, dry: bool) -> ImportReport {
        self.import_heard(only, dry).await.0
    }
    pub async fn import_heard(
        &self,
        only: Option<RecordKind>,
        dry: bool,
    ) -> (ImportReport, Vec<ViewEvent>) {
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let h = heard.clone();
        let emit = move |e: ViewEvent| saman::lock(&h).push(e);
        let r = import_core(
            &self.db,
            &self.mirrors,
            &self.hub,
            &self.root,
            Pick {
                only,
                one: None,
                dry,
                rotation: None,
            },
            Ears {
                emit: &emit,
                deny: &self.deny,
            },
        )
        .await
        .unwrap();
        let heard = saman::lock(&heard).clone();
        (r, heard)
    }
    /// The imported file at P read again; how many graph changes it made.
    pub async fn sync(&self, p: &Path) -> u64 {
        self.mirrors.sync(&self.db, p, &self.deny).await.unwrap()
    }

    /// The user's deny file is TEXT now, and the list of it is in force.
    pub fn deny_file(&self, b: &saman::Blocking, text: &str) {
        let (home, config) = (
            self._dir.path().join("home"),
            self._dir.path().join("config"),
        );
        eitri::replace_file(b, &config.join(norn::deny::DENY_FILE), text.as_bytes()).unwrap();
        self.deny.set(Arc::new(DenyList::load(b, &home, &config)));
    }
    pub async fn count(&self, sql: &'static str) -> i64 {
        self.db
            .read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }
}
