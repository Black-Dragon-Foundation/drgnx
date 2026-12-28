//! The opt-in applied (Task 9b). Personal files are fixtures under a temp HOME; the store is a temp `work.db` with
//! its own graph writer. Nothing here reads `~`.

use super::*;
use crate::deny::{ALLOW_FILE, DENY_FILE, FileDoor};
use crate::parsed::{self, PutParsed};
use crate::store::CoordDb;

const CANARY: &str = "CANARY-9b-reading-4k2q";

/// TEXT as the file at PATH, written through eitri.
fn put_file(b: &saman::Blocking, path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    eitri::replace_file(b, path.as_ref(), text.as_ref()).unwrap();
}

/// The record of an install at DATA: the version before has `work.db` in folder BEFORE.
fn record(b: &saman::Blocking, data: &Path, before: u32) {
    use runstav::install::{Folder, State, Version};
    let version = |id: &str, number: u32| {
        Version::new(id, 1, |_| Folder {
            number,
            made: true,
            copied: None,
        })
    };
    let state = State {
        form: 1,
        needs: 1,
        current: version("c2", before + 1),
        checked: true,
        before: Some(version("c1", before)),
        left: None,
        held: Vec::new(),
        held_versions: Vec::new(),
        retired: Vec::new(),
        linked: true,
    };
    put_file(
        b,
        runstav::install::path(data),
        serde_json::to_vec(&state).unwrap(),
    );
}

/// The test seam where [`apply`] reads what the list denies: a test learns that the revoke got there.
pub(super) mod hooks {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    static ARMED: Mutex<Vec<(PathBuf, oneshot::Sender<()>)>> = Mutex::new(Vec::new());

    /// The next [`super::apply`] on the store at DB says so when it reads.
    pub(super) fn arm(db: &Path) -> oneshot::Receiver<()> {
        let (tell, told) = oneshot::channel();
        saman::lock(&ARMED).push((db.to_path_buf(), tell));
        told
    }

    pub(in crate::privacy) fn reads(db: &Path) {
        let mut armed = saman::lock(&ARMED);
        if let Some(i) = armed.iter().position(|(p, _)| p == db) {
            let (_, tell) = armed.remove(i);
            saman::delivered(tell.send(()), "the revoke's read hook");
        }
    }

    type Held = (PathBuf, Box<dyn FnOnce() + Send>);

    static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

    /// The next [`super::apply`] on the store at DB runs HOLD where it searches the kept copies for the excised bytes.
    pub(super) fn hold_the_copies_search(db: &Path, hold: impl FnOnce() + Send + 'static) {
        saman::lock(&HELD).push((db.to_path_buf(), Box::new(hold)));
    }

    /// Where [`super::apply`] searches the kept copies.
    pub(in crate::privacy) fn copies(db: &Path) {
        let hold = {
            let mut held = saman::lock(&HELD);
            held.iter()
                .position(|(p, _)| p == db)
                .map(|i| held.remove(i).1)
        };
        if let Some(hold) = hold {
            hold();
        }
    }
}

struct Fx {
    dir: tempfile::TempDir,
    home: PathBuf,
    config: PathBuf,
    _db: CoordDb,
    writer: WriterHandle,
    /// A plan file outside `~/org` whose todo names the reading list.
    plan: String,
}

impl Fx {
    fn reading(&self, b: &saman::Blocking) -> PathBuf {
        eitri::fs::canonicalize(b, self.home.join("org/reading.org")).unwrap()
    }

    fn notes(&self, b: &saman::Blocking) -> PathBuf {
        eitri::fs::canonicalize(b, self.home.join("org/notes.org")).unwrap()
    }

    /// A plain write of the opt-in file (not a command's), its size different each time.
    fn allow(&self, b: &saman::Blocking, paths: &[&Path]) {
        let paths: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        put_file(
            b,
            self.config.join(ALLOW_FILE),
            json!({"version": 1, "paths": paths}).to_string(),
        );
    }

    fn deny_entries(&self, b: &saman::Blocking, entries: Value) {
        put_file(
            b,
            self.config.join(DENY_FILE),
            json!({"version": 1, "entries": entries}).to_string(),
        );
    }

    fn list(&self, b: &saman::Blocking) -> Arc<DenyList> {
        Arc::new(DenyList::load(b, &self.home, &self.config))
    }

    /// The scan's put: the reading list as a spec (its title the canary) and a todo of the plan file that names it (a
    /// plan's own head is the records importer's, never the scan's).
    async fn put_spec(&self, b: &saman::Blocking) {
        self.put_titled(b, CANARY, 1.0).await;
    }

    /// [`Fx::put_spec`] with TITLE for the reading list, read at MTIME.
    async fn put_titled(&self, b: &saman::Blocking, title: &str, mtime: f64) {
        let deny = self.list(b);
        let (r, p) = (
            self.reading(b).to_string_lossy().into_owned(),
            self.plan.clone(),
        );
        let req: PutParsed = serde_json::from_value(json!({"sources": [
            {"source": {"kind": "spec", "path": r}, "mtime": mtime,
             "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": title, "data": {"path": r, "line": 1}}]},
            {"source": {"kind": "file", "path": p}, "mtime": 2.0,
             "entities": [{"id": format!("todo:{p}#1"), "kind": "todo", "title": "P",
                           "data": {"path": p, "line": 1}}],
             "links": [{"src": format!("todo:{p}#1"), "kind": "relates", "dst": format!("spec:{r}")}]}
        ]}))
        .unwrap();
        let a = self
            .writer
            .write(TxMeta::new("scan:/w", Class::System, "scan"), move |tx| {
                // the writer's thread is no runtime's: it takes its own token
                saman::entry(|b| parsed::put(b, tx, &deny, req)).unwrap()
            })
            .await
            .unwrap();
        assert!(a.value.refused.is_empty(), "{:?}", a.value.refused);
    }

    fn ro(&self) -> urdr::Connection {
        urdr::open_readonly(self.writer.path()).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.ro().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// No row, and no byte of `work.db` or its WAL, holds the canary.
    fn no_canary(&self, b: &saman::Blocking) {
        let like = format!("%{CANARY}%");
        let n: i64 = self
            .ro()
            .query_row(
                "select (select count(*) from entity where coalesce(title, '') || coalesce(data, '') like ?1) \
                      + (select count(*) from entity_hist where coalesce(title, '') || coalesce(data, '') like ?1)",
                [&like],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "a row holds the canary");
        for f in ["work.db", "work.db-wal"] {
            let bytes = eitri::fs::read(b, self.dir.path().join(f)).unwrap_or_default();
            assert!(
                !bytes.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()),
                "{f} holds the canary"
            );
        }
    }

    fn applied(&self) -> Applied {
        applied_in(&self.ro()).unwrap()
    }

    /// A dated backup and an export that hold the canary, as copies made before the revoke would.
    fn plant_copies(&self, b: &saman::Blocking) -> (PathBuf, PathBuf) {
        let backup = self.dir.path().join("backup/work-pre7-19990101.db");
        let export = self.dir.path().join("export/entities.jsonl");
        for f in [&backup, &export] {
            eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
            put_file(b, f, format!("an old copy: {CANARY}"));
        }
        (backup, export)
    }
}

async fn fx(b: &saman::Blocking) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    eitri::fs::create_dir_all_async(home.join("org"))
        .await
        .unwrap();
    eitri::fs::create_dir_all_async(&config).await.unwrap();
    put_file(b, home.join("org/reading.org"), format!("* {CANARY}\n"));
    put_file(b, home.join("org/notes.org"), "* private\n");
    let plans = dir.path().join("work/docs/plans");
    eitri::fs::create_dir_all_async(&plans).await.unwrap();
    let plan = eitri::fs::canonicalize_async(&plans)
        .await
        .unwrap()
        .join("p.md");
    put_file(b, &plan, "# P\n");
    let db = crate::store::tests::coord_at(dir.path().join("work.db")).await;
    let writer = db.graph_writer().unwrap().clone();
    Fx {
        plan: plan.to_string_lossy().into_owned(),
        home,
        config,
        _db: db,
        writer,
        dir,
    }
}

/// The reading list opted in and applied, and the scan's put of it.
async fn opted_in(b: &saman::Blocking, f: &Fx) {
    f.allow(b, &[&f.reading(b)]);
    let r = apply(&f.writer, f.list(b)).await.unwrap();
    assert_eq!(r.added, [f.reading(b)]);
    assert_eq!(r.excised, 0);
    f.put_spec(b).await;
    assert_eq!(
        f.count("select count(*) from entity where kind = 'spec' and retired_tx is null"),
        1
    );
}

#[test]
fn revoke_excises_what_came_in() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let (backup, export) = f.plant_copies(b);
            f.allow(b, &[]);
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            assert_eq!(r.removed, [f.reading(b)]);
            assert_eq!(r.excised, 1);
            assert_eq!(
                r.notice.as_deref(),
                Some("personal-file opt-ins changed: +0 / −1; 1 excised")
            );
            // the copies outside the store are listed, not touched
            assert_eq!(r.backups_holding, std::slice::from_ref(&backup));
            assert_eq!(r.exports_holding, std::slice::from_ref(&export));
            assert!(
                eitri::fs::present_async(&backup).await && eitri::fs::present_async(&export).await
            );
            // the user's confirmed request deletes the backup; never the export, nor a file that is no copy
            let stray = f.dir.path().join("stray.db");
            put_file(b, &stray, "x");
            assert_eq!(
                delete_copies(
                    b,
                    f.writer.path(),
                    &[backup.clone(), export.clone(), stray.clone()]
                ),
                std::slice::from_ref(&backup)
            );
            assert!(!eitri::fs::present_async(&backup).await);
            assert!(
                eitri::fs::present_async(&export).await && eitri::fs::present_async(&stray).await
            );
            // the spec retired and excised, its link from the todo retired, its file forgotten; the todo stays
            let spec = format!("spec:{}", f.reading(b).display());
            let retired: bool = f
                .ro()
                .query_row(
                    "select retired_tx is not null from entity where id = ?1",
                    [&spec],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(retired);
            assert_eq!(
                f.count(&format!(
                    "select count(*) from link where tx_to = {SENTINEL} and kind = 'relates'"
                )),
                0
            );
            assert_eq!(
                f.count("select count(*) from parsed_file where path like '%reading.org'"),
                0
            );
            assert_eq!(
                f.count("select count(*) from entity where kind = 'todo' and retired_tx is null"),
                1
            );
            assert_eq!(
                f.count(
                    "select count(*) from excise_log where reason = 'personal-file opt-in revoked'"
                ),
                1
            );
            f.no_canary(b);
            // applied again: nothing left to do, nothing written
            let tx_before = f.count("select max(id) from tx");
            let again = apply(&f.writer, f.list(b)).await.unwrap();
            assert_eq!(again.notice, None);
            assert_eq!(f.count("select max(id) from tx"), tx_before);
        })
    })
    .unwrap();
}

// the search of the kept copies for the excised bytes reads every backup and export: it runs on a blocking class, so the
// runtime's other tasks go on while it is held. The runtime of the test has one thread: a task that ticks while the
// search is held shows that the search is not on that thread. The wait is a bound on a failure only.
#[test]
fn the_search_of_the_copies_does_not_hold_the_runtime() {
    saman::entry(|b| {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            f.plant_copies(b);
            f.allow(b, &[]);
            let ticks = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let advanced = Arc::new(AtomicBool::new(false));
            let ticker = saman::spawn("test-privacy-ticker", {
                let (ticks, stop) = (ticks.clone(), stop.clone());
                async move {
                    while !stop.load(Ordering::Acquire) {
                        ticks.fetch_add(1, Ordering::AcqRel);
                        tokio::task::yield_now().await;
                    }
                }
            });
            hooks::hold_the_copies_search(f.writer.path(), {
                let (ticks, advanced) = (ticks.clone(), advanced.clone());
                move || {
                    let at = ticks.load(Ordering::Acquire);
                    let began = stund::real::instant();
                    while began.elapsed() < std::time::Duration::from_secs(10) {
                        if ticks.load(Ordering::Acquire) >= at + 3 {
                            advanced.store(true, Ordering::Release);
                            return;
                        }
                        std::thread::park_timeout(std::time::Duration::from_millis(2));
                    }
                }
            });
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            stop.store(true, Ordering::Release);
            ticker.await.unwrap();
            assert_eq!(
                r.backups_holding.len(),
                1,
                "the search still finds the copy"
            );
            assert!(
                advanced.load(Ordering::Acquire),
                "the runtime's tasks stood still while the copies were searched"
            );
        })
    })
    .unwrap();
}

#[test]
fn an_added_hard_tier_entry_is_ignored() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            f.allow(b, &[&f.notes(b)]);
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            assert!(r.added.is_empty(), "{:?}", r.added);
            assert!(
                r.ignored.iter().any(|w| w.contains("hard tier")),
                "{:?}",
                r.ignored
            );
            assert_eq!(
                r.notice.as_deref(),
                Some("personal-file opt-ins changed: +0 / −0; 1 ignored")
            );
            assert!(f.applied().opt_ins.is_empty());
            assert!(matches!(
                f.list(b).check(b, &f.notes(b)),
                Verdict::Denied {
                    tier: deny::Tier::Hard,
                    ..
                }
            ));
        })
    })
    .unwrap();
}

#[test]
fn a_change_by_anything_raises_a_notice() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let mut watch = Watch::default();
            // the first tick: nothing to apply, nothing said
            assert_eq!(tick(&mut watch, &deny, |l| apply(&f.writer, l)).await, None);
            assert!(watch.applied.is_some());
            // a plain write of the file, as any process of the user's may make
            f.allow(b, &[&f.reading(b)]);
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("a notice");
            assert_eq!(
                r.notice.as_deref(),
                Some("personal-file opt-ins changed: +1 / −0")
            );
            assert_eq!(
                deny.held().now().check(b, &f.reading(b)),
                Verdict::OptedIn,
                "the new list is in force"
            );
            // unchanged file: no tick work
            assert_eq!(tick(&mut watch, &deny, |l| apply(&f.writer, l)).await, None);
            f.put_spec(b).await;
            f.allow(b, &[]);
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("a notice");
            assert_eq!(r.removed, [f.reading(b)]);
            assert_eq!(r.excised, 1);
            // each notice is an event row (counts only, never a path)
            let rows: Vec<(String, String)> = {
                let c = f.ro();
                let mut s = c
            .prepare(
                "select summary, coalesce(data, '') from event where kind = 'status' order by id",
            )
            .unwrap();
                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect()
            };
            assert_eq!(
                rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "personal-file opt-ins changed: +1 / −0",
                    "personal-file opt-ins changed: +0 / −1; 1 excised"
                ]
            );
            assert!(rows.iter().all(|r| !r.1.contains("reading")));
            f.no_canary(b);
        })
    })
    .unwrap();
}

/// A list that could not be read and is repaired by its permissions alone has the same bytes and the same mtime: its stamp
/// is another one all the same, so the tick reads it again.
#[test]
fn a_change_of_the_permissions_alone_is_a_change_of_the_file() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("list.json");
        eitri::fs::write(b, &file, "{}").unwrap();
        let mode = |m| {
            eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(m)).unwrap();
            stamp(b, &file).unwrap()
        };
        let mut seen = mode(0o600);
        // the clock of the file system ticks: a change in the same tick has the same time
        skuld::wait_until("the change time moves", 10, || {
            let last = std::mem::replace(&mut seen, mode(0o600));
            assert_eq!(
                (last.0, last.1),
                (seen.0, seen.1),
                "the content is the same"
            );
            (last != seen).then_some(())
        });
    })
    .unwrap();
}

#[test]
fn a_change_while_the_hub_was_down_is_applied_at_start() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            // the hub is down: the file changes, nobody sees it
            f.allow(b, &[]);
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let mut watch = Watch::default();
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("applied at start");
            assert_eq!(r.removed, [f.reading(b)]);
            assert_eq!(r.excised, 1);
            f.no_canary(b);
            assert!(f.applied().opt_ins.is_empty());
        })
    })
    .unwrap();
}

#[test]
fn delete_copies_refuses_names_that_leave_the_data_folder() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            let (backup, _) = f.plant_copies(b);
            let elsewhere = tempfile::tempdir().unwrap();
            let outside = elsewhere.path().join("work-pre7-2.db");
            put_file(b, &outside, "keep me");
            // a link among the backups to a file outside, and the backup named through `..`
            let link = f.dir.path().join("backup/work-pre7-3.db");
            eitri::fs::symlink_async(&outside, &link).await.unwrap();
            let dotted = f.dir.path().join("backup/../backup/work-pre7-19990101.db");
            let gone = delete_copies(
                b,
                f.writer.path(),
                &[
                    dotted,
                    outside.clone(),
                    link.clone(),
                    f.dir.path().join("work.db"),
                ],
            );
            assert!(gone.is_empty(), "{gone:?}");
            assert!(
                eitri::fs::present_async(&backup).await
                    && eitri::fs::present_async(&outside).await
                    && eitri::fs::present_async(&link).await
            );
            assert!(eitri::fs::present_async(&f.dir.path().join("work.db")).await);
            // the plain name of the copy goes
            assert_eq!(
                delete_copies(b, f.writer.path(), std::slice::from_ref(&backup)),
                std::slice::from_ref(&backup)
            );
            assert!(
                !eitri::fs::present_async(&backup).await
                    && eitri::fs::present_async(&outside).await
            );
        })
    })
    .unwrap();
}

#[test]
fn delete_copies_keeps_a_file_made_again_under_the_same_name() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            let (backup, _) = f.plant_copies(b);
            let data = f.dir.path();
            let listed = |b: &saman::Blocking| [(backup.clone(), mark(b, &backup).unwrap())];
            let before = listed(b);
            // between the list and the yes, a new backup takes the name
            eitri::fs::remove_file(b, &backup).unwrap();
            put_file(b, &backup, "another day's rows");
            let gone = delete_copies_in(b, data, f.writer.path(), &before);
            assert!(gone.is_empty(), "{gone:?}");
            assert!(eitri::fs::present_async(&backup).await);
            // the list of the file as it is now deletes it
            let gone = delete_copies_in(b, data, f.writer.path(), &listed(b));
            assert_eq!(gone, std::slice::from_ref(&backup));
        })
    })
    .unwrap();
}

#[test]
fn delete_copies_refuses_a_listed_copy_that_resolves_outside() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            // backup/ itself is a link to a folder elsewhere: its file is listed under the data folder's name, is a regular
            // file, and resolves outside, so only the canonical-path check keeps it
            let elsewhere = tempfile::tempdir().unwrap();
            let theirs = elsewhere.path().join("work-pre7-19990101.db");
            put_file(b, &theirs, "keep me");
            eitri::fs::symlink_async(elsewhere.path(), f.dir.path().join("backup"))
                .await
                .unwrap();
            let named = f.dir.path().join("backup/work-pre7-19990101.db");
            assert!(deletable_copies(b, f.writer.path()).contains(&named));
            assert!(delete_copies(b, f.writer.path(), std::slice::from_ref(&named)).is_empty());
            assert!(eitri::fs::present_async(&theirs).await);
        })
    })
    .unwrap();
}

#[test]
fn the_stores_of_other_versions_are_copies_and_the_one_in_use_is_not() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            let data = f.dir.path();
            let mut theirs = Vec::new();
            for name in ["stores/work.1/work.db", "stores/work.1/work.db-wal"] {
                let file = data.join(name);
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                put_file(b, &file, "an older store");
                theirs.push(file);
            }
            // with no record, each can be the only copy of newer days: named, never removed
            let jobs = data.join("stores/jobs.1/work.db");
            eitri::fs::create_dir_all(b, jobs.parent().unwrap()).unwrap();
            put_file(b, &jobs, "not work");
            assert_eq!(deletable_copies(b, f.writer.path()), Vec::<PathBuf>::new());
            assert!(delete_copies(b, f.writer.path(), &theirs).is_empty());
            // the version before: it may go, and the deletion says its cost
            record(b, data, 1);
            assert_eq!(deletable_copies(b, f.writer.path()), theirs);
            assert_eq!(way_back_note(b, data, &theirs), Some(WAY_BACK_LOST));
            assert_eq!(delete_copies(b, f.writer.path(), &theirs), theirs);
            assert!(eitri::fs::present_async(f.writer.path()).await);
            assert!(eitri::fs::present_async(&jobs).await);
        })
    })
    .unwrap();
}

// after `update --back` a held row can name a hub store that is in use now: it is no older copy, so no answer says to
// remove it
#[test]
fn a_held_store_file_that_is_in_use_again_is_not_named() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (data, hub) = (d.path().join("data"), d.path().join("hub"));
        let [in_use, older, backup] = [
            hub.join("jobs.db"),
            hub.join("stores/jobs.1/jobs.db"),
            data.join("backup/old.db"),
        ];
        for file in [&in_use, &older, &backup] {
            eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
            put_file(b, file, "a store");
        }
        let held = vec![in_use, older.clone(), backup.clone()];
        assert_eq!(
            split_held(b, &data, Some(&hub), held),
            (vec![older], vec![backup])
        );
    })
    .unwrap();
}
#[test]
fn a_tick_driven_change_deletes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let (backup, export) = f.plant_copies(b);
            // anything (an agent too) edits the file: the hub excises and lists, and deletes no copy
            f.allow(b, &[]);
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let r = tick(&mut Watch::default(), &deny, |l| apply(&f.writer, l))
                .await
                .expect("a notice");
            assert_eq!(r.excised, 1);
            assert_eq!(r.backups_holding, std::slice::from_ref(&backup));
            assert!(
                eitri::fs::present_async(&backup).await && eitri::fs::present_async(&export).await
            );
        })
    })
    .unwrap();
}

#[test]
fn an_added_deny_entry_excises_what_came_in() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let docs = std::path::Path::new(&f.plan)
                .parent()
                .unwrap()
                .to_path_buf();
            f.deny_entries(b, json!([{"kind": "folder", "path": docs}]));
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            assert_eq!(r.denied_added.len(), 1);
            // the todo under the denied folder goes; the reading list stays opted in
            assert_eq!(r.excised, 1);
            assert_eq!(
                f.count("select count(*) from entity where kind = 'todo' and retired_tx is null"),
                0
            );
            // a deny file with a mistake drops every opt-in, but it is no decision of the user: the reading list stays
            put_file(b, f.config.join(DENY_FILE), "{not json");
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            assert_eq!((r.excised, r.removed.len()), (0, 0));
            // the file is right again and says more: the reading list goes
            f.deny_entries(
                b,
                json!([{"kind": "folder", "path": docs}, {"kind": "file", "path": f.reading(b)}]),
            );
            let r = apply(&f.writer, f.list(b)).await.unwrap();
            assert_eq!((r.excised, r.denied_added.len()), (1, 1));
            f.no_canary(b);
        })
    })
    .unwrap();
}

/// What the store holds of records: each entity, version and link, and the applied state.
fn records(f: &Fx) -> Vec<String> {
    let c = f.ro();
    let mut out = Vec::new();
    let applied = format!("select value from meta where key = '{APPLIED_KEY}'");
    for sql in [
        "select id || ' ' || coalesce(title, '') || ' ' || coalesce(retired_tx, 'live') from entity order by n",
        "select n || '.' || ver || ' ' || coalesce(title, '') from entity_hist order by n, ver",
        "select src || ' ' || kind || ' ' || dst || ' ' || tx_to from link order by src, kind, dst, tx_to",
        &applied,
    ] {
        let mut s = c.prepare(sql).unwrap();
        out.extend(
            s.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap),
        );
    }
    out
}

/// How each notice of a file with a fault ends.
const WAITS: &str = ": nothing is removed from the work graph until the file is right";

/// A fault of one of the two files is no decision of the user, so it deletes nothing: each fault drops the opt-ins, and
/// the records of the opted-in file stay as they are, with their versions and links.
#[test]
fn a_file_with_a_fault_deletes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        saman::block_on_current(async {
            let faults = [
                (DENY_FILE, "{not json", 0o600),
                (DENY_FILE, r#"{"version": 2, "entries": []}"#, 0o600),
                (
                    DENY_FILE,
                    r#"{"version": 1, "entries": [{"kind": "file"}]}"#,
                    0o600,
                ),
                (DENY_FILE, r#"{"version": 1, "entries": []}"#, 0o666),
                // `/usr` is a folder: the entry holds as it stands, with a warning
                (
                    DENY_FILE,
                    r#"{"version": 1, "entries": [{"kind": "file", "path": "/usr"}]}"#,
                    0o600,
                ),
                (ALLOW_FILE, "{not json", 0o600),
                (ALLOW_FILE, r#"{"version": 2, "paths": []}"#, 0o600),
                (ALLOW_FILE, r#"{"version": 1, "paths": []}"#, 0o666),
            ];
            let mut wrong = Vec::new();
            for (file, text, mode) in faults {
                let f = fx(b).await;
                opted_in(b, &f).await;
                // a second version of the record
                f.put_titled(b, &format!("{CANARY} again"), 3.0).await;
                assert!(f.count("select count(*) from entity_hist") > 0);
                let before = records(&f);
                let at = f.config.join(file);
                put_file(b, &at, text);
                eitri::fs::set_permissions(b, &at, std::fs::Permissions::from_mode(mode)).unwrap();
                let list = f.list(b);
                assert!(list.opt_ins().is_empty(), "{file} {text}: no opt-in holds");
                let r = apply(&f.writer, list).await.unwrap();
                // the notice names the file and the wait, and no path: an agent may read it
                let said = r.notice.as_deref().unwrap_or_default();
                let told = said.starts_with(file)
                    && said.ends_with(WAITS)
                    && !said.contains("/usr")
                    && !said.contains(f.home.to_str().unwrap());
                if r.excised != 0 || records(&f) != before || !told {
                    wrong.push(format!(
                        "{file} {text} {mode:o}: {} excised, {said:?}",
                        r.excised
                    ));
                }
                assert!(!r.ignored.is_empty(), "{file} {text}: the problem is named");
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        })
    })
    .unwrap();
}

/// An opted-in file that is not there (it was moved, or its disk is away) opens nothing, but the user did not take its
/// entry out: its records stay. It comes back, and the entry opens it again.
#[test]
fn an_opted_in_file_that_is_not_there_keeps_its_records() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let (before, reading) = (records(&f), f.reading(b));
            eitri::fs::remove_file(b, &reading).unwrap();
            let list = f.list(b);
            assert!(list.refusal(b, &reading).is_some(), "it opens nothing");
            assert_eq!(list.file(b, &reading), FileDoor::Waits);
            let r = apply(&f.writer, list).await.unwrap();
            assert_eq!((r.excised, r.removed.len()), (0, 0));
            assert_eq!(f.applied().opt_ins, [reading.to_str().unwrap()]);
            put_file(b, &reading, format!("* {CANARY}\n"));
            let list = f.list(b);
            assert_eq!(list.check(b, &reading), Verdict::OptedIn);
            let r = apply(&f.writer, list).await.unwrap();
            assert_eq!((r.excised, r.added.len()), (0, 0));
            let same = |all: Vec<String>| -> Vec<String> {
                all.into_iter().filter(|l| !l.starts_with('{')).collect()
            };
            assert_eq!(same(records(&f)), same(before));
        })
    })
    .unwrap();
}

/// What the user decides still removes the records of a file that is not there: its entry taken out, or an entry of the
/// deny file for it. An entry in the hard tier keeps nothing.
#[test]
fn a_decision_of_the_user_removes_the_records_of_a_file_that_is_not_there() {
    saman::entry(|b| {
        saman::block_on_current(async {
            for denied in [false, true] {
                let f = fx(b).await;
                opted_in(b, &f).await;
                let (reading, notes) = (f.reading(b), f.notes(b));
                eitri::fs::remove_file(b, &reading).unwrap();
                eitri::fs::remove_file(b, &notes).unwrap();
                f.allow(b, &[&reading, &notes]);
                let list = f.list(b);
                assert!(!list.keeps(b, &notes), "the hard tier");
                assert_eq!(apply(&f.writer, list).await.unwrap().excised, 0);
                if denied {
                    f.deny_entries(b, json!([{"kind": "file", "path": reading}]));
                } else {
                    f.allow(b, &[]);
                }
                let list = f.list(b);
                assert_eq!(list.file(b, &reading), FileDoor::Denied);
                let r = apply(&f.writer, list).await.unwrap();
                assert_eq!(r.excised, 1, "denied: {denied}");
                f.no_canary(b);
            }
        })
    })
    .unwrap();
}

/// The hub's tick, with no restart: the deny file breaks (nothing goes, and the user is told that it waits), then it is
/// right again with one entry more, and an opt-in is taken out in the same moment: both are applied.
#[test]
fn the_repaired_file_is_applied_at_the_next_tick() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let mut watch = Watch::default();
            tick(&mut watch, &deny, |l| apply(&f.writer, l)).await;
            let before = records(&f);
            put_file(b, f.config.join(DENY_FILE), "{not json");
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("the user is told");
            assert_eq!(
                r.notice.as_deref(),
                Some(
                    "personal-notes-deny.json: not JSON (key must be a string at line 1 column 2): nothing is removed from \
                     the work graph until the file is right"
                )
            );
            assert_eq!(records(&f), before);
            // the same file: said once
            assert_eq!(
                tick(&mut watch, &deny, |l| apply(&f.writer, l)).await,
                None
            );
            f.deny_entries(b, json!([{"kind": "file", "path": f.plan}]));
            f.allow(b, &[]);
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("applied");
            assert_eq!(r.removed, [f.reading(b)]);
            assert_eq!((r.denied_added.len(), r.excised), (1, 2));
            f.no_canary(b);
        })
    })
    .unwrap();
}

/// A new deny entry in a file that others can write may not be the user's: it waits, the records stay, and they go at the
/// tick after the permissions are right. The opt-in stays the user's word through all of it.
#[test]
fn a_deny_entry_in_a_file_that_others_can_write_waits() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            opted_in(b, &f).await;
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let mut watch = Watch::default();
            tick(&mut watch, &deny, |l| apply(&f.writer, l)).await;
            let before = records(&f);
            let at = f.config.join(DENY_FILE);
            let mode = |mode| {
                eitri::fs::set_permissions(b, &at, std::fs::Permissions::from_mode(mode)).unwrap();
            };
            f.deny_entries(b, json!([{"kind": "file", "path": f.plan}]));
            mode(0o666);
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("the user is told");
            assert_eq!(
                r.notice,
                Some(format!("{DENY_FILE} is writable by group or others{WAITS}"))
            );
            assert_eq!((r.excised, records(&f)), (0, before));
            mode(0o600);
            let r = tick(&mut watch, &deny, |l| apply(&f.writer, l))
                .await
                .expect("applied");
            assert_eq!((r.denied_added.len(), r.excised), (1, 1));
            assert!(r.removed.is_empty(), "the opt-in stands");
        })
    })
    .unwrap();
}

/// A deny file that goes away while the hub runs is a problem too: what was applied last stays the word of the user, so the
/// file that comes back the same changes nothing.
#[test]
fn a_deny_file_that_goes_away_leaves_the_applied_state() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fx(b).await;
            f.deny_entries(b, json!([{"kind": "file", "path": f.plan}]));
            let deny = SharedDeny::load(b, &f.home, &f.config);
            let mut watch = Watch::default();
            tick(&mut watch, &deny, |l| apply(&f.writer, l)).await;
            let before = records(&f);
            eitri::fs::remove_file(b, f.config.join(DENY_FILE)).unwrap();
            tick(&mut watch, &deny, |l| apply(&f.writer, l)).await;
            assert_eq!(records(&f), before);
            f.deny_entries(b, json!([{"kind": "file", "path": f.plan}]));
            assert_eq!(
                tick(&mut watch, &deny, |l| apply(&f.writer, l)).await,
                None,
                "nothing changed"
            );
        })
    })
    .unwrap();
}

/// The revoke race (call 8), the store's half: a scan's put that is in the writer, with the list it read before the
/// revoke, while the revoke reads what to excise. The revoke reads inside the writer, after that put, so it excises
/// what the put brought in. The interleaving is held by channels, never by a wait.
#[test]
fn a_put_in_the_writer_during_a_revoke_is_excised() {
    saman::entry(|b| {
    saman::block_on_current(async {
        let f = fx(b).await;
        f.allow(b, &[&f.reading(b)]);
        apply(&f.writer, f.list(b)).await.unwrap();
        let r = f.reading(b).to_string_lossy().into_owned();
        let req: PutParsed = serde_json::from_value(json!({"sources": [
        {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
         "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY, "data": {"path": r, "line": 1}}]}
    ]}))
    .unwrap();
        // the put holds the writer, its spec written and not yet committed
        let (held, in_writer) = tokio::sync::oneshot::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (writer, before) = (f.writer.clone(), f.list(b));
        let put = saman::spawn("a put held in the writer", async move {
            writer
                .write(TxMeta::new("scan:/w", Class::System, "scan"), move |tx| {
                    // the writer's thread is no runtime's: it takes its own token
                    saman::entry(|b| {
                        let a = parsed::put(b, tx, &before, req);
                        if a.is_ok() {
                            saman::delivered(held.send(()), "the put's hold");
                            saman::delivered(saman::recv(b, &wait), "the put's release");
                        }
                        a
                    })
                    .unwrap()
                })
                .await
        });
        in_writer.await.unwrap();
        // the revoke reaches its read while the put is still in the writer
        f.allow(b, &[]);
        let read = hooks::arm(f.writer.path());
        let (writer, after) = (f.writer.clone(), f.list(b));
        let revoke = saman::spawn("the revoke", async move { apply(&writer, after).await });
        read.await.unwrap();
        go.send(()).unwrap();
        let put = put.await.unwrap().unwrap();
        assert!(put.value.refused.is_empty(), "{:?}", put.value.refused);
        let r = revoke.await.unwrap().unwrap();
        assert_eq!(r.removed, [f.reading(b)]);
        assert_eq!(r.excised, 1, "the spec the put brought in is excised");
        f.no_canary(b);
    })
}).unwrap();
}

#[test]
fn the_applied_list_is_only_written_here() {
    saman::entry(|b| {
        // no other source names the key
        // eitri refuses a link in any component of a path: the checkout's own are resolved first
        let manifest = eitri::fs::canonicalize(b, env!("CARGO_MANIFEST_DIR")).unwrap();
        let crates = manifest.parent().unwrap();
        let here = manifest.join("src/privacy.rs");
        let mut stack = vec![crates.to_path_buf()];
        let mut others = Vec::new();
        while let Some(dir) = stack.pop() {
            for e in eitri::fs::read_dir(b, &dir).unwrap().flatten() {
                let p = e.path();
                if eitri::fs::is_dir(b, &p) && p.file_name().is_some_and(|n| n != "target") {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs")
                    && p != here
                    && eitri::read_string(b, &p, 16 << 20).is_ok_and(|t| t.contains(APPLIED_KEY))
                {
                    others.push(p);
                }
            }
        }
        assert!(others.is_empty(), "{others:?} name {APPLIED_KEY}");
        // and the store's guard keeps every class but the user's from the key
        let mut g = Guard::default();
        crate::grants::register(&mut g);
        for class in [Class::Agent, Class::Ext, Class::System] {
            assert_eq!(
                guard::check_key(&g, &TxMeta::new("x", class, "t"), APPLIED_KEY),
                Err(WriteError::Refused(PRIVACY_IS_THE_USERS.into()))
            );
        }
        assert_eq!(
            guard::check_key(&g, &meta(), APPLIED_KEY),
            Ok(()),
            "the user's"
        );
    })
    .unwrap();
}
