use super::*;
use norn::deny::DenyList;
use norn::project;
use norn::store::CoordDb;
use norn::write::cards::NewCard;
use runstav::registry::Class;
use urdr::graph::entity::Home;

const MINE: &str = "project:aaaaaaaaaaaa";
const THEIRS: &str = "project:bbbbbbbbbbbb";

fn user() -> Caller {
    Caller {
        class: Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    }
}

fn system() -> TxMeta {
    TxMeta::new("hub", TxClass::System, "test")
}

/// The work store at PATH, opened on a blocking thread.
async fn spawn_db(path: PathBuf) -> CoordDb {
    crate::clock::blocking(move |b| CoordDb::spawn(b, path))
        .await
        .unwrap()
}

/// A store made whole by the schema, with two projects (their `n`).
async fn fixture() -> (tempfile::TempDir, Writer, i64, i64) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("work.db");
    crate::clock::blocking(move |b| norn::schema::make_file(b, &file))
        .await
        .unwrap()
        .unwrap();
    let w = Writer {
        db: spawn_db(dir.path().join("work.db")).await,
        signals: Arc::default(),
    };
    let (a, b) =
        w.db.write(system(), |tx| {
            let p = |root: &str, c: &str| {
                project::ProjectRef::fixture(root, root.trim_start_matches('/'), &[c])
            };
            let bare = |id: &str| id.trim_start_matches("project:").to_owned();
            Ok((
                project::register_as(tx, &p("/r1", "c1"), &bare(MINE))?,
                project::register_as(tx, &p("/r2", "c2"), &bare(THEIRS))?,
            ))
        })
        .await
        .unwrap();
    (dir, w, a, b)
}

async fn access_card(w: &Writer, profile: Option<&str>) -> i64 {
    let data = json!({"session": "s1", "profile": profile, "project": MINE, "target": THEIRS,
                          "reason": "r", "known": true, "choices": ["session", "project", "profile", "refuse"]});
    w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
        cards::card_create(
            tx,
            NewCard {
                job: None,
                task: None,
                kind: Some("access".into()),
                title: Some("s1 asks to read".into()),
                data: Some(data),
            },
            1.0,
        )
    })
    .await
    .unwrap()
}

async fn grants_now(w: &Writer) -> Vec<grants::Grant> {
    w.db.read(|c| {
        Ok(grants::list(
            c,
            &StoreCaller::user(),
            &grants::Filter::default(),
            now(),
        )?)
    })
    .await
    .unwrap()
}

async fn count(w: &Writer, sql: &'static str) -> i64 {
    w.db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .await
        .unwrap()
}

async fn text_of(w: &Writer, sql: &'static str) -> String {
    w.db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .await
        .unwrap()
}

async fn task_write(w: &Writer, p: Value) -> Value {
    tasks_write(w, &user(), serde_json::from_value(p).unwrap())
        .await
        .unwrap()
}

struct Quiet;

impl verk::Hub for Quiet {
    fn sessions(&self) -> mimir::BoxFuture<'_, Option<Vec<verk::SessionRow>>> {
        Box::pin(async { None })
    }
    fn notify(&self) {}
}

const CANARY: &str = "CANARY-u7a-revoke-race-5m1x";

/// A schema-7 store with a graph and the deny-list of a temp HOME, whose `~/org/reading.org` is opted in.
struct Race {
    dir: tempfile::TempDir,
    home: PathBuf,
    config: PathBuf,
    w: Arc<Writer>,
    coord: Arc<Coord>,
    deny: norn::deny::SharedDeny,
}

impl Race {
    async fn new(b: &saman::Blocking) -> Race {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config = dir.path().join("config");
        eitri::fs::create_dir_all_async(home.join("org"))
            .await
            .unwrap();
        eitri::fs::create_dir_all_async(&config).await.unwrap();
        eitri::fs::write_async(home.join("org/reading.org"), format!("* {CANARY}\n"))
            .await
            .unwrap();
        let file = dir.path().join("work.db");
        let db = spawn_db(file.clone()).await;
        db.write(system(), |_| Ok(())).await.unwrap();
        let writer = db.graph_writer().unwrap().clone();
        let deny = norn::deny::SharedDeny::load(b, &home, &config);
        let coord = Coord::new(db.clone(), Arc::new(Quiet)).with_graph(GraphStore {
            writer,
            pool: urdr::graph::ReadPool::open(&file, 2),
            deny: deny.clone(),
        });
        let r = Race {
            w: Arc::new(Writer {
                db,
                signals: Arc::default(),
            }),
            coord: Arc::new(coord),
            dir,
            home,
            config,
            deny,
        };
        r.allow(&[&r.reading(b)]).await;
        r.reload(b).await;
        r
    }

    fn reading(&self, b: &saman::Blocking) -> PathBuf {
        eitri::fs::canonicalize(b, self.home.join("org/reading.org")).unwrap()
    }

    fn writer(&self) -> urdr::graph::WriterHandle {
        self.w.db.graph_writer().unwrap().clone()
    }

    async fn allow(&self, paths: &[&Path]) {
        eitri::fs::write_async(
            self.config.join(norn::deny::ALLOW_FILE),
            json!({"version": 1, "paths": paths}).to_string(),
        )
        .await
        .unwrap();
    }

    /// What a change of the files does: the list loaded, in force at once, then applied.
    async fn reload(&self, b: &saman::Blocking) -> norn::privacy::PrivacyReport {
        let list = Arc::new(DenyList::load(b, &self.home, &self.config));
        self.deny.set(list.clone());
        norn::privacy::apply(&self.writer(), list).await.unwrap()
    }

    /// The user's deny file is not JSON, or (AWAY) it had an entry and is gone: its list is in force.
    async fn stop(&self, b: &saman::Blocking, away: bool) {
        let file = self.config.join(norn::deny::DENY_FILE);
        if away {
            let entry = json!({"kind": "file", "path": self.dir.path().join("other.md")});
            let text = json!({"version": 1, "entries": [entry]}).to_string();
            eitri::fs::write_async(&file, text).await.unwrap();
            self.reload(b).await;
            eitri::fs::remove_file(b, &file).unwrap();
        } else {
            eitri::fs::write_async(&file, "{not json").await.unwrap();
        }
        self.reload(b).await;
    }

    /// The user lets the search go on past the problem.
    fn bypass(&self) {
        let broken = self.deny.held().search().unwrap_err();
        assert!(self.deny.bypass(broken.mark()));
    }

    /// The scan's put of a spec outside `~/org`, its title the canary.
    async fn put_plain(&self) -> Value {
        let p = self.dir.path().join("w/plain.md");
        let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
            {"source": {"kind": "spec", "path": p}, "mtime": 1.0,
             "entities": [{"id": format!("spec:{}", p.display()), "kind": "spec", "title": CANARY,
                           "data": {"path": p, "line": 1}}]}
        ]}))
        .unwrap();
        put_parsed(&self.w, &self.coord, p).await.unwrap()
    }

    /// A task with no path.
    async fn task(&self) {
        self.authored("task:t1", "t", json!({})).await;
    }

    /// A task that names a file outside `~/org`, its title the canary. It is authored, so an export carries it.
    async fn task_of_a_file(&self) {
        let data = json!({"path": self.dir.path().join("w/plain.md")});
        self.authored("task:t2", CANARY, data).await;
    }

    async fn authored(&self, id: &str, title: &str, data: Value) {
        let new = entity::EntityNew {
            id: id.into(),
            kind: "task".into(),
            home: Home::found(None, "a fixture"),
            title: Some(title.into()),
            status: Some("open".into()),
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: entity::Origin::Recorded,
            source: None,
        };
        let write = self.w.db.write(system(), |tx| {
            entity::create(tx, new)?;
            Ok(())
        });
        write.await.unwrap();
    }

    /// `graph/export` into the folder NAME: the answer, and the entities' file.
    async fn export(&self, name: &str) -> (Value, String) {
        let out = self.dir.path().join(name);
        let p = serde_json::from_value(json!({"out": out})).unwrap();
        let a = export_of(&self.w, &self.coord, p).await.unwrap();
        let text = eitri::fs::read_to_string_async(out.join("entities.jsonl"));
        (a, text.await.unwrap())
    }

    async fn canaries(&self) -> i64 {
        let like = format!("%{CANARY}%");
        self.w
            .db
            .read(move |c| {
                Ok(c.query_row(
                    "select count(*) from entity where coalesce(title, '') like ?1",
                    [&like],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap()
    }
}

/// After a revoke the user says no to deleting the backups that hold the file's text; a later `graph/privacy`
/// still lists them (the excise blanked the values, so only the hub's memory can), and deleting them empties it.
#[test]
fn backups_held_after_a_no_are_offered_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let r = race.reading(b).to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let backup = race.dir.path().join("backup/old.db");
            eitri::fs::create_dir_all_async(backup.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&backup, format!("row {CANARY} end"))
                .await
                .unwrap();
            let ask = |delete: Value| {
                let (w, coord) = (race.w.clone(), race.coord.clone());
                async move {
                    let mut p = json!({"reload": true});
                    if !delete.is_null() {
                        p["delete_copies"] = delete;
                    }
                    privacy(&w, &coord, None, serde_json::from_value(p).unwrap())
                        .await
                        .unwrap()
                }
            };
            race.allow(&[]).await;
            let held = json!([backup.to_string_lossy()]);
            let first = ask(Value::Null).await;
            assert_eq!(first["backups_holding"], held);
            // The user said no: the next answer, with nothing new revoked, lists the copy again.
            assert_eq!(ask(Value::Null).await["backups_holding"], held);
            let a = ask(first["backups_listed"].clone()).await;
            assert_eq!(a["backups_removed"], held, "{a}");
            assert_eq!(a["backups_holding"], json!([]), "{a}");
            assert_eq!(ask(Value::Null).await["backups_holding"], json!([]));
        })
    })
    .unwrap();
}

/// The older folders of the hub's stores are searched at a revoke too; each hit is named, with when its folder goes,
/// until the file is gone; no request removes it.
#[test]
fn a_revoke_names_the_older_store_folders_until_they_are_gone() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let hub = race.dir.path().join("hub");
            race.w.db.set_hub_folder(hub.clone());
            let r = race.reading(b).to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                                "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let older = hub.join("stores/jobs.1/jobs.db");
            eitri::fs::create_dir_all_async(older.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&older, format!("row {CANARY} end"))
                .await
                .unwrap();
            let ask = |delete: Value| {
                let (w, coord) = (race.w.clone(), race.coord.clone());
                async move {
                    let mut p = json!({"reload": true});
                    if !delete.is_null() {
                        p["delete_copies"] = delete;
                    }
                    privacy(&w, &coord, None, serde_json::from_value(p).unwrap())
                        .await
                        .unwrap()
                }
            };
            race.allow(&[]).await;
            let named = json!([older.to_string_lossy()]);
            let a = ask(Value::Null).await;
            assert_eq!(a["older_holding"], named, "{a}");
            assert!(
                a["older_goes"]
                    .as_str()
                    .is_some_and(|t| t.contains("drgnx update")),
                "{a}"
            );
            assert!(
                a["notice"]
                    .as_str()
                    .is_some_and(|t| t.contains("older store folders still hold removed text")),
                "{a}"
            );
            let a = ask(json!([{"path": older.to_string_lossy(), "mark": "1.1.1.1"}])).await;
            assert_eq!(a["older_holding"], named, "{a}");
            assert_eq!(a["backups_removed"], json!([]), "{a}");
            assert!(eitri::fs::present_async(&older).await);
            eitri::fs::remove_file(b, &older).unwrap();
            let a = ask(Value::Null).await;
            assert_eq!(a["older_holding"], json!([]), "{a}");
            assert_eq!(a["older_goes"], Value::Null, "{a}");
        })
    })
    .unwrap();
}

/// `graph/privacy {reload}` with a new deny entry for an adopted file takes its records and ends its mirror; the file
/// keeps its text, and the answer says so to the client that asked.
#[test]
fn a_reload_that_denies_an_adopted_file_ends_its_mirror() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let owners = saman::tree::Tree::strict("test-graph", saman::tree::Mode::Together);
            let lane = crate::records::mirror::MirrorLane::default();
            lane.start(&owners, race.deny.clone());
            let root = race.dir.path().join("work");
            let file = root.join("docs/plans/r/p.md");
            let text = "# P\n\n### Task 1: a\n\n- [ ] x\n";
            eitri::fs::create_dir_all_async(file.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&file, text).await.unwrap();
            let one = std::slice::from_ref(&file);
            let r = crate::records::adopt::adopt(&lane, &race.w.db, &root, one, false, false);
            assert_eq!(r.await.unwrap().adopted.len(), 1);
            let was = eitri::fs::read_to_string_async(&file).await.unwrap();
            let entry = json!({"version": 1, "entries": [{"kind": "file", "path": file}]});
            let deny = race.config.join(norn::deny::DENY_FILE);
            eitri::fs::write_async(&deny, entry.to_string())
                .await
                .unwrap();
            let reload = async || {
                let p = serde_json::from_value(json!({"reload": true})).unwrap();
                privacy(&race.w, &race.coord, Some(&lane), p).await.unwrap()
            };
            let a = reload().await;
            assert_eq!(a["excised"], 2, "{a}");
            let said = a["notice"].as_str().unwrap_or_default();
            assert!(said.contains("2 excised"), "{a}");
            assert!(
                said.contains("no longer keeps 1 of your adopted files"),
                "{a}"
            );
            let again = reload().await;
            assert_eq!(again.get("notice"), None, "nothing changed: {again}");
            let state = crate::records::mirror::state(&race.w.db, &file)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(state.word(), "detached");
            assert_eq!(eitri::fs::read_to_string_async(&file).await.unwrap(), was);
        })
    })
    .unwrap();
}

/// `graph/privacy {reload}` with a deny file that has a mistake, or that went away: nothing is deleted, and the answer names
/// the problem. The file that is right again, with an entry for the record, deletes it.
#[test]
fn a_reload_of_a_broken_deny_file_deletes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let r = race.reading(b).to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let reload = || async {
                let p = serde_json::from_value(json!({"reload": true})).unwrap();
                privacy(&race.w, &race.coord, None, p).await.unwrap()
            };
            let file = race.config.join(norn::deny::DENY_FILE);
            eitri::fs::write_async(&file, "{not json").await.unwrap();
            let a = reload().await;
            assert_eq!(a["excised"], 0, "{a}");
            assert!(
                a["ignored"][0].as_str().unwrap().contains("not JSON"),
                "{a}"
            );
            assert_eq!(race.canaries().await, 1);
            let entry = json!({"version": 1, "entries": [{"kind": "file", "path": r}]});
            eitri::fs::write_async(&file, entry.to_string())
                .await
                .unwrap();
            let a = reload().await;
            assert_eq!(a["excised"], 1, "{a}");
            assert_eq!(race.canaries().await, 0);
        })
    })
    .unwrap();
}

/// `graph/put-parsed` while the deny file has a problem or is away: a record with a path is refused with the problem, and
/// the user's bypass lets it in.
#[test]
fn a_put_waits_for_a_right_deny_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for away in [false, true] {
                let race = Race::new(b).await;
                race.stop(b, away).await;
                let a = race.put_plain().await;
                let why = a["refused"][0]["why"].as_str().unwrap_or_default();
                assert!(why.starts_with(norn::deny::DENY_FILE), "{a}");
                assert_eq!(race.canaries().await, 0);
                race.bypass();
                let a = race.put_plain().await;
                assert_eq!(a["refused"], json!([]), "{a}");
                assert_eq!(race.canaries().await, 1);
            }
        })
    })
    .unwrap();
}

/// The same for `graph/record`, whose repository is a path.
#[test]
fn a_record_waits_for_a_right_deny_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for away in [false, true] {
                let race = Race::new(b).await;
                race.task().await;
                let repo = race.dir.path().join("w/repo");
                eitri::fs::create_dir_all_async(&repo).await.unwrap();
                let commits = json!([{"sha": "abcdef0123456789", "date": 1.0, "subject": CANARY}]);
                let p: api::RecordParams = serde_json::from_value(
                    json!({"task": "task:t1", "repo": repo, "commits": commits}),
                )
                .unwrap();
                race.stop(b, away).await;
                let e = record(&race.w, &race.coord, &user(), p.clone()).await;
                let e = e.expect_err("refused").message;
                assert!(e.contains(norn::deny::DENY_FILE), "{e}");
                assert_eq!(race.canaries().await, 0);
                race.bypass();
                record(&race.w, &race.coord, &user(), p).await.unwrap();
                assert_eq!(race.canaries().await, 1);
            }
        })
    })
    .unwrap();
}

/// `graph/export` while the deny file has a problem or is away: a record with a path does not leave, one with no path
/// does, and the answer says why.
#[test]
fn an_export_holds_the_paths_back_until_the_deny_file_is_right() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for away in [false, true] {
                let race = Race::new(b).await;
                race.task().await;
                race.task_of_a_file().await;
                let (_, text) = race.export("right").await;
                assert!(text.contains(CANARY), "{text}");
                race.stop(b, away).await;
                let (a, text) = race.export("held").await;
                assert!(text.contains("task:t1") && !text.contains(CANARY), "{text}");
                let why = a["error"].as_str().unwrap_or_default();
                assert!(why.starts_with(norn::deny::DENY_FILE), "{a}");
                race.bypass();
                let (a, text) = race.export("open").await;
                assert!(text.contains("task:t1") && text.contains(CANARY), "{text}");
                assert!(a["error"].is_null(), "{a}");
            }
        })
    })
    .unwrap();
}

/// The same for `graph/import`, of a folder that another store exported.
#[test]
fn an_import_holds_the_paths_back_until_the_deny_file_is_right() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let from = Race::new(b).await;
            from.task().await;
            from.task_of_a_file().await;
            let (_, text) = from.export("all").await;
            assert!(text.contains(CANARY), "{text}");
            let dir = from.dir.path().join("all");
            for away in [false, true] {
                let race = Race::new(b).await;
                race.stop(b, away).await;
                let bring = || async {
                    let p = serde_json::from_value(json!({"dir": dir})).unwrap();
                    import(&race.w, &race.coord, None, p).await.unwrap()
                };
                let a = bring().await;
                let why = a["error"].as_str().unwrap_or_default();
                assert!(why.starts_with(norn::deny::DENY_FILE), "{a}");
                assert_eq!(race.canaries().await, 0);
                assert!(status_of(&race.w, "task:t1").await.is_some(), "{a}");
                race.bypass();
                let a = bring().await;
                assert!(a["error"].is_null(), "{a}");
                assert_eq!(race.canaries().await, 1, "{a}");
            }
        })
    })
    .unwrap();
}

/// F12: the copies a revoke found are the store's (`held_copy`), not the process's: a restart offers them again.
#[test]
fn held_copies_survive_a_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let r = race.reading(b).to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let backup = race.dir.path().join("backup/old.db");
            eitri::fs::create_dir_all_async(backup.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&backup, format!("row {CANARY} end"))
                .await
                .unwrap();
            race.allow(&[]).await;
            let p = serde_json::from_value(json!({"reload": true})).unwrap();
            privacy(&race.w, &race.coord, None, p).await.unwrap();
            // a new process: only the store remembers (the old writer ends first, joined: its lease is free)
            let old = race.w.db.clone();
            crate::clock::blocking(move |b| old.end(b)).await.unwrap();
            let again = spawn_db(race.dir.path().join("work.db")).await;
            assert_eq!(copies::held(&again).await.unwrap(), vec![backup]);
        })
    })
    .unwrap();
}

#[test]
fn a_copy_held_in_a_folder_or_a_half_removed_one_is_still_offered() {
    saman::block_on_current(async move {
        let (dir, w, _, _) = fixture().await;
        let hub = dir.path().join("hub");
        let going = hub.join("stores/jobs.1.removing/jobs.db");
        eitri::fs::create_dir_all_async(going.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&going, "row").await.unwrap();
        // as the excise held them: a folder that could not be searched, and a file that a stopped removal renamed since
        let was = hub.join("stores/jobs.1/jobs.db");
        norn::privacy::hold(w.db.graph_writer().unwrap(), &[hub.clone(), was])
            .await
            .unwrap();
        assert_eq!(
            copies::held(&w.db).await.unwrap(),
            vec![hub.clone(), going.clone()]
        );
        copies::forget(&w.db, &[]).await.unwrap();
        assert_eq!(copies::held(&w.db).await.unwrap(), vec![hub, going]);
    })
}
/// The revoke race (call 8), the scan's half: a `graph/put-parsed` that resolved its projects before the opt-in
/// was revoked writes after the revoke's excise. It reads the deny-list inside the writer, so it stores nothing
/// of the file. Held by the test seam between resolve and write, never by a wait.
#[test]
fn a_put_resolved_before_a_revoke_stores_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let r = race.reading(b).to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            let (reached, go) = hooks::arm(race.writer().path());
            let (w, coord) = (race.w.clone(), race.coord.clone());
            let scan = crate::clock::spawn_untracked(module_path!(), async move {
                put_parsed(&w, &coord, p).await
            });
            reached.await.unwrap();
            race.allow(&[]).await;
            let revoked = race.reload(b).await;
            assert_eq!(revoked.removed, [race.reading(b)]);
            go.send(()).unwrap();
            let answer = scan.await.unwrap().unwrap();
            assert_eq!(
                answer["refused"].as_array().map(Vec::len),
                Some(1),
                "{answer}"
            );
            assert_eq!(
                race.canaries().await,
                0,
                "the put brought the file in after the revoke"
            );
        })
    })
    .unwrap();
}

/// The same race for `graph/record`: a folder added to the user's deny file while a record resolves.
#[test]
fn a_record_resolved_before_a_deny_entry_stores_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let repo = race.dir.path().join("w/repo");
            eitri::fs::create_dir_all_async(&repo).await.unwrap();
            let repo = eitri::fs::canonicalize_async(&repo).await.unwrap();
            race.w
                .db
                .write(system(), |tx| {
                    entity::create(
                        tx,
                        entity::EntityNew {
                            id: "task:t1".into(),
                            kind: "task".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some("t".into()),
                            status: Some("open".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let p: api::RecordParams = serde_json::from_value(json!({
                "task": "task:t1", "repo": repo,
                "commits": [{"sha": "abcdef0123456789", "date": 1.0, "subject": CANARY}]
            }))
            .unwrap();
            let (reached, go) = hooks::arm(race.writer().path());
            let (w, coord) = (race.w.clone(), race.coord.clone());
            let rec = crate::clock::spawn_untracked(module_path!(), async move {
                record(&w, &coord, &user(), p).await
            });
            reached.await.unwrap();
            eitri::fs::write_async(
                race.config.join(norn::deny::DENY_FILE),
                json!({"version": 1, "entries": [{"kind": "folder", "path": repo}]}).to_string(),
            )
            .await
            .unwrap();
            assert_eq!(race.reload(b).await.denied_added.len(), 1);
            go.send(()).unwrap();
            assert!(rec.await.unwrap().is_err(), "the record is refused");
            assert_eq!(
                race.canaries().await,
                0,
                "the record wrote after the deny entry"
            );
        })
    })
    .unwrap();
}

#[test]
fn tasks_write_answers_the_new_title_and_a_conflict_commits_no_tx_row() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let made = task_write(
            &w,
            json!({"op": "create", "title": "first", "project": MINE}),
        )
        .await;
        let id = made["id"].as_str().unwrap().to_owned();
        let renamed = task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second", "project": MINE}),
        )
        .await;
        assert_eq!(renamed["title"], "second", "{renamed}");
        let txs = count(&w, "select count(*) from tx").await;
        let stale = task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "third", "project": MINE}),
        )
        .await;
        assert!(stale.get("conflict").is_some(), "{stale}");
        assert_eq!(count(&w, "select count(*) from tx").await, txs);
    })
}

#[test]
fn a_tasks_write_sent_again_with_its_key_is_applied_once_and_answers_the_same() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let create = json!({"op": "create", "title": "once", "project": MINE, "req": "r-1"});
        let made = task_write(&w, create.clone()).await;
        let note =
            json!({"op": "note", "id": made["id"], "note": "seen", "project": MINE, "req": "r-2"});
        let noted = task_write(&w, note.clone()).await;
        // the answers were lost: both come again
        assert_eq!(task_write(&w, create).await, made);
        assert_eq!(task_write(&w, note).await, noted);
        let tasks = "select count(*) from entity where kind = 'task'";
        let notes = "select count(*) from entity where kind = 'note'";
        assert_eq!(count(&w, tasks).await, 1);
        assert_eq!(count(&w, notes).await, 1);
        // another key is another write
        let again = json!({"op": "create", "title": "once", "project": MINE, "req": "r-3"});
        assert_ne!(task_write(&w, again).await["id"], made["id"]);
    })
}

/// The registry's class door stops an agent's `graph/grants` first (the row `grants/an-agent-cannot-grant-itself`);
/// this one holds without it.
#[test]
fn grants_refuse_an_agent_past_the_registry() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        for class in [Class::Agent, Class::Service] {
            let caller = Caller {
                class,
                sid: Some("s1".into()),
                job: None,
                conn_id: 2,
            };
            for p in [
                json!({"grant": {"who": "session:s1", "what": "*", "access": "read"}}),
                json!({"revoke": "grant:x"}),
                json!({"edit": {"id": "grant:x", "ops": ["status.done"]}}),
                json!({"grant": {"who": "any-outside", "what": "*", "access": "task-write", "ops": ["note"]}}),
            ] {
                let e = grants_of(&w, &caller, serde_json::from_value(p).unwrap())
                    .await
                    .unwrap_err();
                assert_eq!(e.code, ErrorCode::NotAllowed, "{class:?}");
            }
        }
        assert!(grants_now(&w).await.is_empty());
    })
}

/// `graph grants show WHO --project P --profile NAME`: a grant that names a project or a profile applies to the actor
/// only when the project or profile is given; another project's does not, and an unknown project is refused.
#[test]
fn show_counts_a_project_or_profile_grant_when_the_actor_names_them() {
    saman::block_on_current(async move {
        let (_dir, w, a, b) = fixture().await;
        let call = |p: Value| {
            let w = &w;
            async move { grants_of(w, &user(), serde_json::from_value(p).unwrap()).await }
        };
        for who in [format!("project:{a}"), "profile:claude".to_owned()] {
            call(json!({"grant": {"who": who, "what": format!("project:{a}"),
                "access": "task-write", "ops": ["note"]}}))
            .await
            .unwrap();
        }
        call(
            json!({"grant": {"who": format!("project:{b}"), "what": format!("project:{b}"),
            "access": "task-write", "ops": ["note"]}}),
        )
        .await
        .unwrap();
        let shown = |extra: Value| {
            let mut l = json!({"effective_for": "s-7", "active": true});
            for (k, v) in extra.as_object().unwrap() {
                l[k] = v.clone();
            }
            call(json!({ "list": l }))
        };
        let count = |v: Value| v["grants"].as_array().unwrap().len();
        assert_eq!(
            count(shown(json!({})).await.unwrap()),
            0,
            "no project, no profile"
        );
        assert_eq!(
            count(shown(json!({"project": a.to_string()})).await.unwrap()),
            1
        );
        assert_eq!(count(shown(json!({"profile": "claude"})).await.unwrap()), 1);
        assert_eq!(
            count(
                shown(json!({"project": format!("project:{a}"), "profile": "claude"}))
                    .await
                    .unwrap()
            ),
            2
        );
        assert_eq!(
            count(shown(json!({"project": b.to_string()})).await.unwrap()),
            1
        );
        assert!(shown(json!({"project": "project:no-such"})).await.is_err());
        let alone = call(json!({"list": {"project": a.to_string()}})).await;
        assert!(alone.is_err(), "a project names an actor");
    })
}

/// The user's write grants: made, listed by the actor they apply to, edited and revoked, each a user-class tx.
#[test]
fn task_write_grants_are_made_listed_edited_and_revoked_as_the_user() {
    saman::block_on_current(async move {
        let (_dir, w, a, _b) = fixture().await;
        let call = |p: Value| {
            let w = &w;
            async move { grants_of(w, &user(), serde_json::from_value(p).unwrap()).await }
        };
        let made = call(
            json!({"grant": {"who": "kind:claude", "what": format!("project:{a}"),
            "access": "task-write", "ops": ["note", "status.done"]}}),
        )
        .await
        .unwrap();
        let id = made["grant"]["id"].as_str().unwrap().to_owned();
        assert_eq!(made["grant"]["ops"], json!(["note", "status.done"]));
        assert_eq!(made["grant"]["who"], "kind:claude");
        // the grants that apply to one outside agent: its kind's, not another kind's
        let shown =
            |actor: &'static str| call(json!({"list": {"effective_for": actor, "active": true}}));
        assert_eq!(
            shown("ext:claude:7-ab").await.unwrap()["grants"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            shown("ext:codex:7-ab").await.unwrap()["grants"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        // parked, an unknown who, a write grant without ops, ops on a read grant: refused
        for p in [
            json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "task-write", "ops": ["status.parked"]}}),
            json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "task-write"}}),
            json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "read"}}),
            json!({"grant": {"who": "kind:claude", "what": "*", "access": "task-write", "ops": ["note"]}}),
            json!({"grant": {"who": "session:s", "what": format!("project:{a}"), "access": "read", "ops": ["note"]}}),
        ] {
            assert!(call(p.clone()).await.is_err(), "{p}");
        }
        let edited = call(json!({"edit": {"id": id, "ops": ["note"], "expires": now() + 3600.0}}))
            .await
            .unwrap();
        assert_eq!(edited["edited"], true);
        let gs = grants_now(&w).await;
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0].ops.as_deref(), Some(&["note".to_owned()][..]));
        assert!(gs[0].expires.is_some());
        let cleared = call(json!({"edit": {"id": id, "clear_expires": true}}))
            .await
            .unwrap();
        assert_eq!(cleared["edited"], true);
        assert!(grants_now(&w).await[0].expires.is_none());
        assert_eq!(call(json!({"revoke": id})).await.unwrap()["revoked"], true);
        assert_eq!(
            call(json!({"edit": {"id": id, "ops": ["note"]}}))
                .await
                .unwrap()["edited"],
            false
        );
        // every change is a user-class tx in the history, and nothing else wrote a grant
        assert!(
            count(
                &w,
                "select count(*) from tx where class = 'user' and tool = 'proto:graph/grants'"
            )
            .await
                >= 4
        );
        assert_eq!(
            count(
                &w,
                "select count(*) from tx where class <> 'user' and tool = 'proto:graph/grants'"
            )
            .await,
            0
        );
    })
}

#[test]
fn access_card_settle_makes_a_grant() {
    saman::block_on_current(async move {
        let (_dir, w, a, b) = fixture().await;
        let card = access_card(&w, Some("p1")).await;
        let r = settle(&w, &user(), card, "project".into(), now()).await;
        assert_eq!(r.unwrap(), json!({"settled": true}));
        let gs = grants_now(&w).await;
        assert_eq!(gs.len(), 1);
        assert_eq!(
            (&gs[0].who, &gs[0].what, gs[0].access),
            (&Who::Project(a), &What::Project(b), Access::Read)
        );
        // the requester hears it, and the card is settled once
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1'",
        )
        .await;
        assert_eq!(heard, 1);
        let again = settle(&w, &user(), card, "project".into(), now()).await;
        assert_eq!(again.unwrap(), json!({"settled": false}));
        assert_eq!(grants_now(&w).await.len(), 1);
        // a session grant and a profile grant name the session and its profile
        let card = access_card(&w, Some("p1")).await;
        settle(&w, &user(), card, "session".into(), now())
            .await
            .unwrap();
        let card = access_card(&w, Some("p1")).await;
        settle(&w, &user(), card, "profile".into(), now())
            .await
            .unwrap();
        let whos: Vec<Who> = grants_now(&w).await.into_iter().map(|g| g.who).collect();
        assert!(whos.contains(&Who::Session("s1".into())), "{whos:?}");
        assert!(whos.contains(&Who::Profile("p1".into())), "{whos:?}");
        // a profile choice for a session without one is refused, the card left open
        let card = access_card(&w, None).await;
        let e = settle(&w, &user(), card, "profile".into(), now())
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        let state: String =
            w.db.read(move |c| {
                Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(state, "open");
    })
}

/// Each answer that the editor offers for a card with no list of its own is one that the hub takes.
#[test]
fn each_answer_of_each_kind_of_card_settles_it() {
    use runstav::methods::coord::card_answers;
    saman::block_on_current(async move {
        let (_dir, w, a, _) = fixture().await;
        let mut cards = Vec::new();
        for choice in card_answers("access", false) {
            cards.push((access_card(&w, Some("p1")).await, *choice));
        }
        for choice in card_answers("access", true) {
            cards.push((setting_card(&w, "global", "fill-column").await, *choice));
        }
        for choice in card_answers("close", false) {
            cards.push((close_card(&w, a).await.1, *choice));
        }
        for choice in card_answers("ask", false) {
            let card =
                w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), |tx| {
                    let card = NewCard {
                        job: None,
                        task: None,
                        kind: Some("ask".into()),
                        title: Some("s1 asks".into()),
                        data: Some(json!({})),
                    };
                    cards::card_create(tx, card, 1.0)
                })
                .await
                .unwrap();
            cards.push((card, *choice));
        }
        for (card, choice) in cards {
            let r = settle(&w, &user(), card, choice.into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
        }
    })
}

/// A permission card that the gate itself makes: `allow` opens it, and no other answer of the editor does.
#[test]
fn only_allow_on_a_permission_card_opens_the_gate() {
    use crate::matrix_gate::{ActionCtx, Gate, MatrixGate};
    use norn::matrix::{Action, Role, Who};
    use runstav::methods::coord::card_answers;
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let gate = MatrixGate::default();
        gate.apply_setting(&json!({"preset": "balanced"})).unwrap();
        for (n, choice) in card_answers("matrix", false).iter().enumerate() {
            let asks = gate.clone();
            let asked =
                w.db.write(TxMeta::new("system", TxClass::System, "test"), move |tx| {
                    let who = Who {
                        role: Some(Role::Worker),
                        agent: Some("ext:claude".into()),
                        provider: None,
                    };
                    let ctx = ActionCtx {
                        session: Some(format!("ext:claude:4{n}-abcdef")),
                        ..ActionCtx::default()
                    };
                    asks.check(tx, &who, Action::GraphChange, &ctx, 1.0)
                })
                .await
                .unwrap();
            let Gate::Ask(card) = asked else {
                panic!("{asked:?}");
            };
            let r = settle(&w, &user(), card, (*choice).into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
            let reads = gate.clone();
            let after =
                w.db.read(move |c| Ok(reads.recheck(c, card, 2.0)))
                    .await
                    .unwrap();
            match *choice {
                "allow" => assert_eq!(after, Gate::Allow),
                _ => assert!(matches!(after, Gate::Never(_)), "{choice}: {after:?}"),
            }
        }
    })
}

#[test]
fn an_unknown_choice_is_invalid() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let card = access_card(&w, None).await;
        let e = settle(&w, &user(), card, "maybe".into(), now())
            .await
            .unwrap_err();
        assert_eq!(
            (e.code, e.path.as_deref()),
            (ErrorCode::InvalidParams, Some("choice"))
        );
        assert!(grants_now(&w).await.is_empty());
        let open = count(&w, "select count(*) from card where state = 'open'").await;
        assert_eq!(open, 1);
    })
}

#[test]
fn resolved_on_an_access_card_is_refuse() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        for choice in ["resolved", "refuse"] {
            let card = access_card(&w, Some("p1")).await;
            let r = settle(&w, &user(), card, choice.into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
        }
        assert!(grants_now(&w).await.is_empty());
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%refused%'",
        )
        .await;
        assert_eq!(heard, 2);
    })
}

/// A user's task in project A, and a close card an agent proposed at its version: (task id, card).
async fn close_card(w: &Writer, a: i64) -> (String, i64) {
    let id =
        w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
            let mut u = StoreCaller::user();
            u.project = Some(a);
            match tracker::op(
                tx,
                &u,
                &tracker::CloseRule::default(),
                TaskOp::Create {
                    title: "the task".into(),
                    body: None,
                    priority: None,
                    labels: Vec::new(),
                    acceptance: None,
                    parent: None,
                },
            )? {
                TaskAnswer::Done { id, .. } => Ok(id),
                other => panic!("{other:?}"),
            }
        })
        .await
        .unwrap();
    let task = id.clone();
    let card =
        w.db.write(system(), move |tx| {
            let e = entity::by_id(tx.sql(), &task)?.unwrap();
            Ok(notices::close_card(
                tx,
                notices::Close {
                    entity: e.n,
                    task: &e.id,
                    title: "the task",
                    ver: e.ver,
                    by: "agent:s1",
                    note: None,
                },
                1.0,
            )?)
        })
        .await
        .unwrap();
    (id, card)
}

async fn status_of(w: &Writer, id: &str) -> Option<String> {
    let id = id.to_owned();
    w.db.read(move |c| Ok(entity::by_id(c, &id)?.and_then(|e| e.status)))
        .await
        .unwrap()
}

#[test]
fn close_accept_sets_done() {
    saman::block_on_current(async move {
        let (_dir, w, a, _) = fixture().await;
        let (id, card) = close_card(&w, a).await;
        let r = settle(&w, &user(), card, "accept".into(), now()).await;
        assert_eq!(r.unwrap(), json!({"settled": true}));
        assert_eq!(status_of(&w, &id).await.as_deref(), Some("done"));
        // the change is the user's
        let actor = text_of(
            &w,
            "select t.actor from entity e join tx t on t.id = e.updated_tx where e.kind = 'task'",
        )
        .await;
        assert_eq!(actor, "user");
    })
}

#[test]
fn close_accept_on_a_changed_task_conflicts() {
    saman::block_on_current(async move {
        let (_dir, w, a, _) = fixture().await;
        let (id, card) = close_card(&w, a).await;
        let task = id.clone();
        w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
            let e = entity::by_id(tx.sql(), &task)?.unwrap();
            Ok(tracker::op(
                tx,
                &StoreCaller::user(),
                &tracker::CloseRule::default(),
                TaskOp::Update {
                    id: task.clone(),
                    ver: e.ver,
                    title: Some("renamed".into()),
                    body: None,
                    priority: None,
                    acceptance: None,
                    status: None,
                },
            )?)
        })
        .await
        .unwrap();
        let e = settle(&w, &user(), card, "accept".into(), now())
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert!(e.message.starts_with("conflict"), "{}", e.message);
        assert_ne!(status_of(&w, &id).await.as_deref(), Some("done"));
        let state: String =
            w.db.read(move |c| {
                Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(state, "open", "the card stays open");
    })
}

#[test]
fn close_reject_notifies() {
    saman::block_on_current(async move {
        let (_dir, w, a, _) = fixture().await;
        let (id, card) = close_card(&w, a).await;
        let before = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1'",
        )
        .await;
        let r = settle(&w, &user(), card, "reject".into(), now()).await;
        assert_eq!(r.unwrap(), json!({"settled": true}));
        assert_ne!(status_of(&w, &id).await.as_deref(), Some("done"));
        let after = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1'",
        )
        .await;
        assert_eq!(after, before + 1);
        let text = text_of(
            &w,
            "select text from message where recipient = 'agent:s1' order by id desc limit 1",
        )
        .await;
        assert!(text.contains("close rejected"), "{text}");
    })
}

#[test]
fn settings_are_user_only() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        eitri::fs::create_dir_all_async(&config).await.unwrap();
        let at = dir.path().to_path_buf();
        let (_store, runtime) = crate::clock::blocking(move |b| vitni::runtime_db::open(b, &at))
            .await
            .unwrap()
            .unwrap();
        let hub = Arc::new(hattr::Settings::new());
        hub.open(config, runtime);
        let set = |on, project: Option<&str>| api::SettingsParams {
            get: None,
            set: Some(api::SettingsSet {
                only_user_closes: Some(on),
                project: project.map(String::from),
            }),
        };
        assert_eq!(
            settings(&hub, &user(), set(true, None)).await.unwrap(),
            json!({"only_user_closes": true})
        );
        // any other class is refused at the method
        for class in [Class::Agent, Class::Service] {
            let caller = Caller { class, ..user() };
            let e = settings(&hub, &caller, set(false, None)).await.unwrap_err();
            assert_eq!(e.message, grants::SETTINGS_ARE_THE_USERS);
        }
        let get = api::SettingsParams {
            get: Some(runstav::methods::Empty::default()),
            set: None,
        };
        assert_eq!(
            settings(&hub, &user(), get).await.unwrap(),
            json!({"only_user_closes": true})
        );
    })
}

#[test]
fn a_projects_own_value_beats_the_users_for_its_tasks_only() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        eitri::fs::create_dir_all_async(&config).await.unwrap();
        let at = dir.path().to_path_buf();
        let ((_store, runtime), door) = crate::clock::blocking(move |b| {
            (
                vitni::runtime_db::open(b, &at).unwrap(),
                project::Door::in_dir(b, &at),
            )
        })
        .await
        .unwrap();
        let hub = Arc::new(hattr::Settings::new());
        hub.bind_projects(door);
        hub.open(config, runtime);
        let (mine, theirs) = (dir.path().join("mine"), dir.path().join("theirs"));
        eitri::fs::create_dir_all_async(&mine).await.unwrap();
        eitri::fs::create_dir_all_async(&theirs).await.unwrap();
        let set = |on, project: Option<&Path>| api::SettingsParams {
            get: None,
            set: Some(api::SettingsSet {
                only_user_closes: Some(on),
                project: project.map(|p| p.to_string_lossy().into_owned()),
            }),
        };
        settings(&hub, &user(), set(true, None)).await.unwrap();
        settings(&hub, &user(), set(false, Some(&mine)))
            .await
            .unwrap();
        assert!(!hub.only_user_closes_in(Some(mine)).await);
        assert!(hub.only_user_closes_in(Some(theirs)).await);
        assert!(hub.only_user_closes_in(None).await);
    })
}

/// An excise of a task whose title a kept backup and a session transcript both hold; `flags` are the
/// `rotate_backups` / `transcripts` params. Returns the answer and the two files.
async fn excise_with_copies(flags: Value) -> (Value, PathBuf, PathBuf, tempfile::TempDir) {
    const TEXT: &str = "secret title of the task";
    let (dir, w, _, _) = fixture().await;
    let made = task_write(&w, json!({"op": "create", "title": TEXT, "project": MINE})).await;
    let id = made["id"].as_str().unwrap().to_owned();
    let backup = dir.path().join("backup/old.db");
    let sessions = dir.path().join("hub/sessions");
    eitri::fs::create_dir_all_async(backup.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::create_dir_all_async(&sessions).await.unwrap();
    let transcript = sessions.join("s1.jsonl");
    eitri::fs::write_async(&backup, format!("row {TEXT} end"))
        .await
        .unwrap();
    eitri::fs::write_async(&transcript, format!("{{\"text\": \"{TEXT}\"}}\n"))
        .await
        .unwrap();
    // an older folder of a hub store: searched, never removed
    let older = dir.path().join("hub/stores/jobs.1/jobs.db");
    eitri::fs::create_dir_all_async(older.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(&older, format!("row {TEXT} end"))
        .await
        .unwrap();
    let mut p = json!({"target": id, "reason": "r"});
    let export = dir.path().join("export/demo/task.md");
    eitri::fs::create_dir_all_async(export.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(&export, format!("# {TEXT}\n"))
        .await
        .unwrap();
    p.as_object_mut()
        .unwrap()
        .extend(flags.as_object().unwrap().clone());
    let dirs = StoreDirs {
        home: dir.path().join("home"),
        config: dir.path().join("config"),
        hub: dir.path().join("hub"),
        checkpoints: eykt::snapshot::Checkpoints::unguarded(
            dir.path().join("hub").join("checkpoints"),
        ),
    };
    let a = excise_of(&w, Some(&dirs), &user(), serde_json::from_value(p).unwrap())
        .await
        .unwrap();
    (a, backup, transcript, dir)
}

/// The excise deletes no copy, whatever the request says: it lists each one and keeps it, so that the user can be asked
/// for each file by name. The transcripts are redacted when asked.
#[test]
fn the_excise_lists_the_backups_and_never_removes_one() {
    saman::block_on_current(async move {
        let (a, backup, transcript, dir) =
            excise_with_copies(json!({"rotate_backups": true, "transcripts": true})).await;
        assert!(eitri::fs::present_async(&backup).await, "{a}");
        assert_eq!(
            a["backups_holding"],
            json!([backup.to_string_lossy()]),
            "{a}"
        );
        let export = dir.path().join("export/demo/task.md");
        assert!(eitri::fs::present_async(&export).await, "{a}");
        assert_eq!(
            a["exports_holding"],
            json!([export.to_string_lossy()]),
            "{a}"
        );
        let older = dir.path().join("hub/stores/jobs.1/jobs.db");
        assert_eq!(a["older_holding"], json!([older.to_string_lossy()]), "{a}");
        assert!(eitri::fs::present_async(&older).await);
        // held, so that `graph/privacy` offers them again: the backup too
        let held: Vec<String> = urdr::open_readonly(&dir.path().join("work.db"))
            .unwrap()
            .prepare("select path from held_copy order by path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            held,
            [backup.to_string_lossy(), older.to_string_lossy()],
            "{a}"
        );
        assert_eq!(
            a["transcripts_redacted"],
            json!([transcript.to_string_lossy()]),
            "{a}"
        );
        assert_eq!(a["transcripts_holding"], json!([]), "{a}");
        let t = eitri::fs::read_to_string_async(&transcript).await.unwrap();
        assert!(!t.contains("secret title"), "{t}");
    })
}

/// A `work.db` that the record does not list can be the only copy of newer days: it is named and never removed.
#[test]
fn the_excise_never_removes_a_work_db_that_can_be_the_only_copy() {
    saman::block_on_current(async move {
        const TEXT: &str = "secret title of the task";
        let (dir, w, _, _) = fixture().await;
        let made = task_write(&w, json!({"op": "create", "title": TEXT, "project": MINE})).await;
        let id = made["id"].as_str().unwrap().to_owned();
        let older = dir.path().join("stores/work.3/work.db");
        eitri::fs::create_dir_all_async(older.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&older, format!("row {TEXT} end"))
            .await
            .unwrap();
        let p = json!({"target": id, "reason": "r", "rotate_backups": true});
        let a = excise_of(&w, None, &user(), serde_json::from_value(p).unwrap())
            .await
            .unwrap();
        assert!(eitri::fs::present_async(&older).await, "{a}");
        assert_eq!(a["backups_holding"], json!([]), "{a}");
        assert_eq!(a["older_holding"], json!([older.to_string_lossy()]), "{a}");
        assert!(a["older_goes"].is_string(), "{a}");
    })
}

/// Without the flags both copies stay as they were and the answer lists them as still holding the text.
#[test]
fn the_excise_leaves_the_copies_alone_unless_asked() {
    saman::block_on_current(async move {
        let (a, backup, transcript, dir) = excise_with_copies(json!({})).await;
        let older = dir.path().join("hub/stores/jobs.1/jobs.db");
        assert_eq!(
            a["backups_holding"],
            json!([backup.to_string_lossy()]),
            "{a}"
        );
        assert_eq!(a["older_holding"], json!([older.to_string_lossy()]), "{a}");
        assert!(a["older_goes"].is_string(), "{a}");
        assert_eq!(
            a["transcripts_holding"],
            json!([transcript.to_string_lossy()]),
            "{a}"
        );
        assert_eq!(a["transcripts_redacted"], json!([]), "{a}");
        assert_eq!(
            eitri::fs::read_to_string_async(&backup).await.unwrap(),
            "row secret title of the task end"
        );
        assert!(
            eitri::fs::read_to_string_async(&transcript)
                .await
                .unwrap()
                .contains("secret title of the task")
        );
    })
}

/// URDR-EXCISE-OF-MUTANTS-1: the answer of `graph/excise` reports each count of what the excise did (pinned
/// field by field, so a dropped field fails here).
#[test]
fn the_excise_answer_reports_each_count() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let made = task_write(
            &w,
            json!({"op": "create", "title": "first title of the task", "project": MINE}),
        )
        .await;
        let id = made["id"].as_str().unwrap().to_owned();
        task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second title of the task", "project": MINE}),
        )
        .await;
        // a third tx whose note quotes the title: it is blanked too
        let n = count(&w, "select n from entity where kind = 'task'").await;
        let mut noted = TxMeta::new("agent:s1", TxClass::Agent, "test");
        noted.note = Some("because first title of the task".into());
        w.db.graph_writer()
            .unwrap()
            .write(noted, move |tx| {
                urdr::graph::entity::update(
                    tx,
                    n,
                    None,
                    urdr::graph::entity::Changes {
                        body: Some(Some("a body".into())),
                        ..Default::default()
                    },
                )
                .map(|_| ())
            })
            .await
            .unwrap();
        let before = count(&w, "select max(id) from tx").await;
        let p: api::ExciseParams =
            serde_json::from_value(json!({"target": id, "reason": "r"})).unwrap();
        let a = excise_of(&w, None, &user(), p).await.unwrap();
        let after = count(&w, "select max(id) from tx").await;
        assert_eq!(after, before + 1, "the excise is one tx");
        assert_eq!(a["tx"], json!(after), "{a}");
        assert_eq!(a["entities"], json!(1), "{a}");
        assert_eq!(a["versions"], json!(3), "{a}");
        assert_eq!(a["txs_blanked"], json!(1), "{a}");
        assert_eq!(a["blanked"], json!(2), "{a}");
    })
}

/// The user's `graph/revert`: `cascade` only says what a tx's revert or a version put back would do (nothing is
/// written); without it the entity is put back to the version.
#[test]
fn a_cascade_revert_writes_nothing_and_a_version_is_put_back() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let made = task_write(
            &w,
            json!({"op": "create", "title": "first", "project": MINE}),
        )
        .await;
        let id = made["id"].as_str().unwrap().to_owned();
        task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second", "project": MINE}),
        )
        .await;
        let t = count(&w, "select max(id) from tx").await;
        let n = count(&w, "select n from entity where kind = 'task'").await;
        let txs = count(&w, "select count(*) from tx").await;
        let me = user();
        let rev = |p: Value| revert(&w, &me, serde_json::from_value(p).unwrap());
        for p in [
            json!({"tx": t, "cascade": true}),
            json!({"entity": id, "ver": 1, "cascade": true}),
        ] {
            let r = rev(p.clone()).await.unwrap();
            assert_eq!(
                (&r["listed"], &r["reverted"]["entities"]),
                (&json!(true), &json!([n])),
                "{p}: {r}"
            );
            assert_eq!(
                r["reverted"]["entities_total"],
                json!(1),
                "the total is next to the list: {p}: {r}"
            );
            assert_eq!(count(&w, "select count(*) from tx").await, txs, "{p}");
            let title = text_of(&w, "select title from entity where kind = 'task'").await;
            assert_eq!(title, "second", "{p}");
        }
        let r = rev(json!({"entity": id, "ver": 1})).await.unwrap();
        assert_eq!(r["reverted"]["entities"], json!([n]), "{r}");
        assert_eq!(
            (
                &r["reverted"]["entities_total"],
                &r["reverted"]["links_total"]
            ),
            (&json!(1), &json!(0)),
            "the totals are next to the lists: {r}"
        );
        assert!(r.get("listed").is_none(), "{r}");
        let title = text_of(&w, "select title from entity where kind = 'task'").await;
        assert_eq!(title, "first");
    })
}

/// The user's `graph/proposed`: `accept` marks an agent's proposed tx accepted and keeps its change; `reject`
/// reverts it (a proposed entity is retired).
#[test]
fn the_user_accepts_and_rejects_proposed_txs() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let mut propose = Vec::new();
        for id in ["task:p1", "task:p2"] {
            let mut m = TxMeta::new("agent:s1", TxClass::Agent, "mcp:task_write/create");
            m.session = Some("s1".into());
            m.state = urdr::graph::TxState::Proposed;
            let t =
                w.db.write(m, move |tx| {
                    entity::create(
                        tx,
                        entity::EntityNew {
                            id: id.into(),
                            kind: "task".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(id.into()),
                            status: Some("open".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(tx.id())
                })
                .await
                .unwrap();
            propose.push(t);
        }
        let state = |t: i64| {
            w.db.read(move |c| {
                Ok(c.query_row("select state from tx where id = ?1", [t], |r| {
                    r.get::<_, String>(0)
                })?)
            })
        };
        let me = user();
        let decide = |p: Value| proposed(&w, &me, serde_json::from_value(p).unwrap());
        let r = decide(json!({"accept": [propose[0]]})).await.unwrap();
        assert!(r["reverted"].is_object(), "{r}");
        assert_eq!(state(propose[0]).await.unwrap(), "accepted");
        let r = decide(json!({"reject": [propose[1]]})).await.unwrap();
        let p2 = count(&w, "select n from entity where id = 'task:p2'").await;
        assert_eq!(r["reverted"]["entities"], json!([p2]), "{r}");
        assert_eq!(state(propose[1]).await.unwrap(), "reverted");
        let live = count(
            &w,
            "select count(*) from entity where kind = 'task' and retired_tx is null",
        )
        .await;
        assert_eq!(live, 1, "p1 kept, p2 retired");
    })
}

/// An access card that names no session can't be settled with `session`: refused, no grant, the card open.
#[test]
fn a_session_choice_on_a_card_without_a_session_is_refused() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let data = json!({"profile": "p1", "project": MINE, "target": THEIRS, "reason": "r", "known": true,
                          "choices": ["session", "project", "profile", "refuse"]});
        let card =
            w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
                cards::card_create(
                    tx,
                    NewCard {
                        job: None,
                        task: None,
                        kind: Some("access".into()),
                        title: Some("asks to read".into()),
                        data: Some(data),
                    },
                    1.0,
                )
            })
            .await
            .unwrap();
        let e = settle(&w, &user(), card, "session".into(), now())
            .await
            .unwrap_err();
        assert!(e.message.contains("names no session"), "{}", e.message);
        assert!(grants_now(&w).await.is_empty());
        let open = count(&w, "select count(*) from card where state = 'open'").await;
        assert_eq!(open, 1);
    })
}

/// Review finding 10 (Task 15b: `expires` = the session's end for `session`): a session grant from an access card
/// expires; a project or profile grant lasts until it is revoked.
#[test]
fn a_session_grant_from_an_access_card_expires() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let at = now();
        let card = access_card(&w, Some("p1")).await;
        settle(&w, &user(), card, "session".into(), at)
            .await
            .unwrap();
        let card = access_card(&w, Some("p1")).await;
        settle(&w, &user(), card, "project".into(), at)
            .await
            .unwrap();
        let gs = grants_now(&w).await;
        let session = gs
            .iter()
            .find(|g| g.who == Who::Session("s1".into()))
            .unwrap();
        let ends = session.expires.expect("a session grant expires");
        assert!(ends > at, "{ends} after {at}");
        assert!(ends <= at + SESSION_GRANT_SECS, "a day at most: {ends}");
        assert!(session.active(at) && !session.active(ends));
        let project = gs
            .iter()
            .find(|g| matches!(g.who, Who::Project(_)))
            .unwrap();
        assert_eq!(project.expires, None);
    })
}

/// A settings access card (Task 32) of session s1 asking for NAME in SCOPE.
async fn setting_card(w: &Writer, scope: &str, name: &str) -> i64 {
    let data = json!({"session": "s1", "profile": "p1", "job": null, "project": "r1", "project_n": null,
                          "setting": {"scope": scope, "name": name, "value": "100", "reason": "r", "root": null},
                          "choices": ["once", "session", "refuse"]});
    w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
        cards::card_create(
            tx,
            NewCard {
                job: None,
                task: None,
                kind: Some("access".into()),
                title: Some("s1 asks to set".into()),
                data: Some(data),
            },
            1.0,
        )
    })
    .await
    .unwrap()
}

async fn card_state(w: &Writer, card: i64) -> String {
    w.db.read(move |c| {
        Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
    })
    .await
    .unwrap()
}

/// Task 32: `session` makes an options grant of the card's one setting for its session (a day), `once` one of a
/// minute that is revoked after the propose; `refuse` and `resolved` none. The session hears each.
#[test]
fn a_settings_card_settles_into_a_grant_of_one_setting() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let at = now();
        let card = setting_card(&w, "global", "fill-column").await;
        let r = settle(&w, &user(), card, "session".into(), at).await;
        assert_eq!(r.unwrap(), json!({"settled": true}));
        let gs = grants_now(&w).await;
        assert_eq!(gs.len(), 1);
        let g = &gs[0];
        assert_eq!(
            (&g.who, &g.what, g.access, &g.names),
            (
                &Who::Session("s1".into()),
                &What::OptionsGlobal,
                Access::Options,
                &Some(vec!["fill-column".to_string()])
            )
        );
        let near = |e: Option<f64>, want: f64| e.is_some_and(|e| (e - want).abs() < 0.01);
        assert!(near(g.expires, at + SESSION_GRANT_SECS), "{:?}", g.expires);
        assert!(g.active(at));
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' \
             and text like 'your settings request (card %): allowed for this session: fill-column%'",
        )
        .await;
        assert_eq!(heard, 1);
        // a project scope's grant is options:project; once is spent at once (no tools: nothing proposed, and the
        // session hears that too)
        let card = setting_card(&w, "shared", "tab-width").await;
        settle(&w, &user(), card, "once".into(), at).await.unwrap();
        let gs = grants_now(&w).await;
        let once = gs
            .iter()
            .find(|g| g.names == Some(vec!["tab-width".to_string()]))
            .unwrap();
        assert_eq!(once.what, What::OptionsProject);
        assert!(
            near(once.expires, at + ONCE_GRANT_SECS),
            "{:?}",
            once.expires
        );
        assert_eq!(once.status, "spent");
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%allowed once: tab-width%'",
        )
        .await;
        assert_eq!(heard, 1);
        let failed = count(
            &w,
            "select count(*) from message where text like '%allowed, but it could not be proposed%'",
        )
        .await;
        assert_eq!(failed, 2);
        let mut done = 0;
        for choice in ["refuse", "resolved"] {
            let card = setting_card(&w, "global", "fill-column").await;
            let r = settle(&w, &user(), card, choice.into(), at).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
            assert_ne!(card_state(&w, card).await, "open", "{choice}");
            done = card;
        }
        assert_eq!(grants_now(&w).await.len(), 2);
        let refused = count(
            &w,
            "select count(*) from message where text like '%refused: fill-column stays as it is'",
        )
        .await;
        assert_eq!(refused, 2);
        // settled once (a card whose follow-up is done; one whose follow-up failed waits on the user again:
        // `norn::lifecycle::card`)
        let again = settle(&w, &user(), done, "session".into(), at).await;
        assert_eq!(again.unwrap(), json!({"settled": false}));
        assert_eq!(grants_now(&w).await.len(), 2);
    })
}

/// F12: a crash between a settings card's settle and its proposal loses nothing: the card stays settled with its
/// follow-up pending, and the hub's start finishes it once.
#[test]
fn an_allowed_card_proposes_after_a_crash() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let card = setting_card(&w, "global", "fill-column").await;
        follow_ups::crash_before_follow_up();
        settle(&w, &user(), card, "session".into(), now())
            .await
            .unwrap();
        let tried = "select count(*) from message where text like '%allowed, but it could not be proposed%'";
        assert_eq!(count(&w, tried).await, 0, "the follow-up did not run");
        assert_eq!(follow_ups::on_start(&w, None).await, 1);
        assert_eq!(count(&w, tried).await, 1);
        assert_eq!(follow_ups::on_start(&w, None).await, 0, "once");
    })
}

/// Task 32: a choice of another card kind is invalid; a card whose request no longer holds (a deny-listed or a
/// glob name) is refused and stays open.
#[test]
fn a_settings_card_is_the_users_and_is_checked_again() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let card = setting_card(&w, "global", "fill-column").await;
        for choice in ["project", "profile", "maybe"] {
            let e = settle(&w, &user(), card, choice.into(), now())
                .await
                .unwrap_err();
            assert_eq!(
                (e.code, e.path.as_deref()),
                (ErrorCode::InvalidParams, Some("choice")),
                "{choice}"
            );
        }
        assert_eq!(card_state(&w, card).await, "open");
        assert!(grants_now(&w).await.is_empty());
        for name in ["agents.profiles", "after-save-hook", "fill-*"] {
            let card = setting_card(&w, "global", name).await;
            let e = settle(&w, &user(), card, "session".into(), now())
                .await
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidParams, "{name}: {}", e.message);
            assert_eq!(card_state(&w, card).await, "open", "{name}");
            // refusing it still works
            let r = settle(&w, &user(), card, "refuse".into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{name}");
        }
        assert!(grants_now(&w).await.is_empty());
    })
}

/// Task 32: `settings/confirm` settles only an agent's proposed tx of `settings_change`; ok accepts it, else it is
/// reverted; the agent hears either.
#[test]
fn settings_confirm_settles_only_a_proposed_settings_change() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let propose = |tool: &'static str, id: &'static str| {
            let mut m = TxMeta::new("agent:s1", TxClass::Agent, tool);
            m.session = Some("s1".into());
            m.state = urdr::graph::TxState::Proposed;
            w.db.write(m, move |tx| {
                entity::create(
                    tx,
                    entity::EntityNew {
                        id: id.into(),
                        kind: "task".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some(id.into()),
                        status: Some("open".into()),
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({}),
                        origin: entity::Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(tx.id())
            })
        };
        let other = propose("mcp:task_write/create", "task:p1").await.unwrap();
        let mine = propose(verk::settings::PROPOSED_TOOL, "task:p2")
            .await
            .unwrap();
        let mine2 = propose(verk::settings::PROPOSED_TOOL, "task:p3")
            .await
            .unwrap();
        let wr = &w;
        let confirm = |caller: Caller, tx: i64, ok: bool| {
            let p = serde_json::from_value(json!({"tx": tx, "ok": ok, "error": "no"})).unwrap();
            async move { settings_confirm(wr, &caller, p).await }
        };
        let e = confirm(user(), other, true).await.unwrap_err();
        assert!(
            e.message
                .contains("not an agent's proposed settings change"),
            "{}",
            e.message
        );
        assert_eq!(
            confirm(user(), mine, true).await.unwrap(),
            json!({"state": "accepted"})
        );
        assert_eq!(
            confirm(user(), mine2, false).await.unwrap(),
            json!({"state": "reverted"})
        );
        let e = confirm(user(), mine, true).await.unwrap_err();
        assert!(
            e.message.contains("not an agent's proposed"),
            "{}",
            e.message
        );
        let states = text_of(
            &w,
            "select group_concat(state, ' ') from (select state from tx where tool like 'mcp:%' order by id)",
        )
        .await;
        assert_eq!(states, "proposed accepted reverted");
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like 'your settings change (tx %'",
        )
        .await;
        assert_eq!(heard, 2);
    })
}

#[test]
fn tools_resolution_task_then_profile_then_on() {
    for (task, profile, on) in [
        (None, None, true),
        (None, Some(false), false),
        (None, Some(true), true),
        (Some(true), Some(false), true),
        (Some(false), Some(true), false),
        (Some(false), None, false),
    ] {
        assert_eq!(
            tool_sets(task, profile),
            ToolSets {
                tracker: on,
                debug: false
            },
            "{task:?} {profile:?}"
        );
    }
}

/// A browser row's card for session s1 (in PLAN), as the matrix gate makes it (Balanced asks a chat for all three
/// rows).
async fn browser_card(w: &Writer, a: &str, plan: Option<&str>, facts: Value) -> i64 {
    use crate::matrix_gate::{ActionCtx, Gate, MatrixGate};
    let ctx = ActionCtx {
        session: Some("s1".into()),
        plan: plan.map(Into::into),
        facts: serde_json::from_value(facts).unwrap(),
        ..ActionCtx::default()
    };
    let a = norn::matrix::Action::from_id(a).unwrap();
    let g = MatrixGate::default();
    g.set_cap("s1", false);
    g.apply_setting(&json!({"preset": "balanced"})).unwrap();
    let who = norn::matrix::Who {
        role: Some(norn::matrix::Role::Chat),
        ..norn::matrix::Who::default()
    };
    let gate =
        w.db.write(system(), move |tx| g.check(tx, &who, a, &ctx, now()))
            .await
            .unwrap();
    let Gate::Ask(card) = gate else {
        panic!("asked: {gate:?}")
    };
    card
}

async fn user_plan(w: &Writer, id: &'static str) {
    w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
        entity::create(
            tx,
            entity::EntityNew {
                id: id.into(),
                kind: "plan".into(),
                home: Home::found(None, "a fixture"),
                title: Some("p".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: entity::Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

fn private(target: &str, addr: &str, class: &str) -> Value {
    json!({"target": {"host_port": target}, "addr": addr, "class": class})
}

/// Each choice of a browser card writes its grant in the user's settle: once (the card's window, the web card's
/// first host only), session, plan, a LAN literal's /24 and all private; `allow` is once.
#[test]
fn a_browser_card_settles_into_its_grant() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        user_plan(&w, "plan:p1").await;
        let at = now();
        let lan = private("192.168.1.20:8080", "192.168.1.20:8080", "lan");
        // in an order where no grant already covers the next card's question (the gate would allow it, no card)
        let cases: [(&str, Value, &str, Option<&str>); 6] = [
            (
                "browser.web",
                json!({"host": "example.com:443"}),
                "plan",
                Some("plan:p1"),
            ),
            (
                "browser.web",
                json!({"host": "example.com:443"}),
                "allow",
                None,
            ),
            ("browser.private", lan.clone(), "session/cidr", None),
            (
                "browser.private",
                lan.clone(),
                "plan/all-private",
                Some("plan:p1"),
            ),
            ("browser.private", lan.clone(), "session", None),
            ("browser", json!({}), "once", None),
        ];
        for (a, facts, choice, plan) in cases {
            let card = browser_card(&w, a, plan, facts).await;
            let r = settle(&w, &user(), card, choice.into(), at).await;
            assert_eq!(r.unwrap(), json!({"settled": true}), "{a} {choice}");
        }
        let gs = grants_now(&w).await;
        assert_eq!(gs.len(), 6, "{gs:?}");
        let near = |e: Option<f64>, want: f64| e.is_some_and(|e| (e - want).abs() < 0.01);
        let web: Vec<_> = gs
            .iter()
            .filter(|g| matches!(&g.what, What::Matrix { action, .. } if action == "browser.web"))
            .collect();
        // allow → once: the first host, for the window
        let once = web.iter().find(|g| g.expires.is_some()).unwrap();
        assert_eq!(once.who, Who::Session("s1".into()));
        assert!(near(once.expires, at + 600.0), "{:?}", once.expires);
        assert!(
            matches!(&once.what, What::Matrix { host: Some(h), .. } if h == "example.com:443"),
            "{:?}",
            once.what
        );
        let plan = web.iter().find(|g| g.expires.is_none()).unwrap();
        assert_eq!(plan.who, Who::Plan("plan:p1".into()));
        assert!(matches!(&plan.what, What::Matrix { host: None, .. }));
        let targets: Vec<(Who, Option<Value>)> = gs
            .iter()
            .filter_map(|g| match &g.what {
                What::Matrix { action, target, .. } if action == "browser.private" => {
                    Some((g.who.clone(), target.clone()))
                }
                _ => None,
            })
            .collect();
        let s1 = || Who::Session("s1".into());
        for want in [
            (s1(), Some(json!({"host_port": "192.168.1.20:8080"}))),
            (
                s1(),
                Some(json!({"cidr": "192.168.1.0/24", "ports": "8080"})),
            ),
            (Who::Plan("plan:p1".into()), Some(json!("all_private"))),
        ] {
            assert!(targets.contains(&want), "{want:?} in {targets:?}");
        }
        // the session hears each yes
        let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%: allowed (%'",
        )
        .await;
        assert_eq!(heard, 6);
    })
}

/// A choice the card does not list is invalid at `choice` and the card stays open; `deny` is refuse, which marks
/// the card refused and writes no grant; a plan choice for a session with no plan is not listed.
#[test]
fn a_browser_card_takes_only_its_choices_and_records_a_refusal() {
    saman::block_on_current(async move {
        let (_dir, w, _, _) = fixture().await;
        let name = private("printer.local:631", "192.168.1.20:631", "lan");
        let card = browser_card(&w, "browser.private", None, name).await;
        for choice in [
            "plan",
            "session/cidr",
            "session/all-private",
            "project",
            "maybe",
        ] {
            let e = settle(&w, &user(), card, choice.into(), now())
                .await
                .unwrap_err();
            assert_eq!(
                (e.code, e.path.as_deref()),
                (ErrorCode::InvalidParams, Some("choice")),
                "{choice}"
            );
        }
        assert_eq!(card_state(&w, card).await, "open");
        let r = settle(&w, &user(), card, "deny".into(), now()).await;
        assert_eq!(r.unwrap(), json!({"settled": true}));
        assert!(grants_now(&w).await.is_empty());
        let (choice, refused): (String, bool) =
            w.db.read(move |c| {
                Ok(c.query_row(
                    "select choice, json_extract(data, '$.refused') from card where id = ?1",
                    [card],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!((choice.as_str(), refused), ("refuse", true));
    })
}

/// Pattern D. The user saves the deny file and nothing tells the hub: the next question at each door of the graph has the
/// list of that save.
#[test]
fn a_save_of_the_deny_file_is_in_force_at_the_next_question_of_each_door() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            race.task().await;
            race.task_of_a_file().await;
            let (_, text) = race.export("open").await;
            assert!(text.contains(CANARY), "{text}");
            let file = race.config.join(norn::deny::DENY_FILE);
            let save = async |entries: Value| {
                let text = json!({"version": 1, "entries": entries}).to_string();
                eitri::fs::write_async(&file, text).await.unwrap();
            };
            let folder = race.dir.path().join("w");
            eitri::fs::create_dir_all_async(&folder).await.unwrap();
            let kept = json!([{"kind": "folder", "path": folder}]);

            save(kept.clone()).await;
            let (_, text) = race.export("kept").await;
            assert!(text.contains("task:t1") && !text.contains(CANARY), "{text}");
            save(json!([])).await;
            let (_, text) = race.export("again").await;
            assert!(text.contains(CANARY), "{text}");
            let was = race.canaries().await;

            save(kept.clone()).await;
            race.put_plain().await;
            assert_eq!(race.canaries().await, was, "graph/put-parsed");
            let commits = json!([{"sha": "abcdef0123456789", "date": 1.0, "subject": CANARY}]);
            let p = json!({"task": "task:t1", "repo": folder, "commits": commits});
            let p = serde_json::from_value(p).unwrap();
            // refused, or left out: the subject is not stored
            let answer = record(&race.w, &race.coord, &user(), p).await;
            assert_eq!(race.canaries().await, was, "graph/record: {answer:?}");

            // another store brings the same record in
            let into = Race::new(b).await;
            let text = json!({"version": 1, "entries": kept}).to_string();
            let file = into.config.join(norn::deny::DENY_FILE);
            eitri::fs::write_async(&file, text).await.unwrap();
            let p = json!({"dir": race.dir.path().join("again")});
            let p = serde_json::from_value(p).unwrap();
            import(&into.w, &into.coord, None, p).await.unwrap();
            assert_eq!(into.canaries().await, 0, "graph/import");
        })
    })
    .unwrap();
}

/// Pattern D. The user saves the deny file while an export is written: the folder does not stay, whether the new list keeps a
/// record of it out or nobody knows what it says. The next export has none of what is kept out.
#[test]
fn an_export_written_under_an_older_list_does_not_stay() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for broken in [false, true] {
                let race = Race::new(b).await;
                race.task().await;
                race.task_of_a_file().await;
                let out = race.dir.path().join("out");
                let entry = json!({"kind": "folder", "path": race.dir.path().join("w")});
                let kept = json!({"version": 1, "entries": [entry]}).to_string();
                let text = if broken { "{".to_owned() } else { kept };
                let file = race.config.join(norn::deny::DENY_FILE);
                let written = out.join("entities.jsonl");
                race.deny.at_each_step(move |b, step| {
                    // the look after the export is the first one that finds the folder
                    if step == norn::deny::Step::Stamps && eitri::fs::present(b, &written) {
                        eitri::replace_file(b, &file, text.as_bytes()).unwrap();
                    }
                });
                let p = serde_json::from_value(json!({"out": out})).unwrap();
                let e = export_of(&race.w, &race.coord, p).await.unwrap_err();
                assert!(e.message.contains("nothing is exported"), "{e:?}");
                assert!(!eitri::fs::present(b, &out), "broken: {broken}");
                let (_, text) = race.export("out").await;
                assert!(!text.contains(CANARY), "{text}");
            }
        })
    })
    .unwrap();
}

/// Pattern D. The user saves the deny file while an import writes: what the new list keeps out goes again at once.
#[test]
fn what_an_import_wrote_under_an_older_list_goes_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let from = Race::new(b).await;
            from.task().await;
            from.task_of_a_file().await;
            from.export("all").await;
            let race = Race::new(b).await;
            let entry = json!({"kind": "folder", "path": from.dir.path().join("w")});
            let text = json!({"version": 1, "entries": [entry]}).to_string();
            let file = race.config.join(norn::deny::DENY_FILE);
            let looks = std::sync::atomic::AtomicUsize::new(0);
            race.deny.at_each_step(move |b, step| {
                // the first look is the one before the import
                if step == norn::deny::Step::Stamps
                    && looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
                {
                    eitri::replace_file(b, &file, text.as_bytes()).unwrap();
                }
            });
            let p = json!({"dir": from.dir.path().join("all")});
            let p = serde_json::from_value(p).unwrap();
            import(&race.w, &race.coord, None, p).await.unwrap();
            assert_eq!(race.canaries().await, 0);
            assert!(status_of(&race.w, "task:t1").await.is_some());
        })
    })
    .unwrap();
}

/// Pattern D. The hub has the newer list and has applied it already, and then the disk gives no answer: what an import wrote
/// under the older list goes all the same, because the hub does not apply that list a second time.
#[test]
fn what_a_known_list_denies_goes_also_when_the_next_look_fails() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let race = Race::new(b).await;
            let was = race.deny.look().await.now();
            let entry = json!({"kind": "folder", "path": race.dir.path().join("w")});
            let text = json!({"version": 1, "entries": [entry]}).to_string();
            let file = race.config.join(norn::deny::DENY_FILE);
            eitri::replace_file(b, &file, text.as_bytes()).unwrap();
            race.deny.look().await;
            race.task_of_a_file().await;
            assert_eq!(race.canaries().await, 1);
            race.deny
                .at_each_step(|_, _| panic!("the disk gives nothing"));
            crate::records::if_moved(None, &race.w.db, &race.deny, &was)
                .await
                .unwrap();
            assert_eq!(race.canaries().await, 0);
        })
    })
    .unwrap();
}
