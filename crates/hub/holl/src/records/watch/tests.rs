//! The mirrors' OS watch: a hand edit of a mirror reaches its records from the OS's word alone, with no poll.
//! test-pattern: D (a temp org folder and work.db, the real OS watch on its folder).

use super::*;
use std::sync::Mutex;

/// [`stjorn::records::fixture::fixed`]: one blocking hop, and the owners of the fixture start.
async fn fix() -> stjorn::records::fixture::Fix {
    stjorn::records::fixture::fixed().await
}

const PLAN: &str = "# W\n\n### Task 1: a\n\n- [ ] x\n";

async fn title(db: &norn::store::CoordDb) -> String {
    db.read(|c| {
        Ok(c.query_row(
            "select title from entity where kind = 'task' and retired_tx is null",
            [],
            |r| r.get::<_, String>(0),
        )?)
    })
    .await
    .unwrap()
}

/// M1: a hand edit of a mirror is seen through the OS watch on its folder and applied: no poll, no timer.
#[test]
fn a_mirror_edit_is_seen_without_a_poll() {
    saman::block_on_current(async move {
        let f = fix().await;
        let p = f.root.join("docs/plans/x/w.md");
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, PLAN).await.unwrap();
        let r = stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = heard.clone();
        let worker = Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            Arc::new(move |name: &str, body| saman::lock(&h).push((name.to_owned(), body))),
        );
        let mut watch = Watch::start().unwrap();
        watch.set(std::slice::from_ref(&p));
        eitri::fs::write_async(&p, PLAN.replace("Task 1: a", "Task 1: renamed"))
            .await
            .unwrap();
        // each word of the OS is taken as it comes, until the edit's
        while !title(&f.db).await.contains("renamed") {
            let seen = watch.next().await.expect("the watch is open");
            on_seen(&worker, &mut watch, seen).await;
        }
        assert!(
            saman::lock(&heard)
                .iter()
                .any(|(n, b)| n == "mirror-state" && b["path"] == p.to_string_lossy().as_ref()),
            "the move was broadcast"
        );
    })
}

/// The OS tells only of changes after a folder's watch begins: a mirror edited between its last read and the start of
/// its folder's watch (an edit saved in place right after `records/adopt`, while the follower's pass read it half
/// written) is looked at once the watch begins, so its edit is never lost.
#[test]
fn an_edit_made_before_the_folders_watch_began_is_seen_when_it_begins() {
    saman::block_on_current(async move {
        let f = fix().await;
        let p = f.root.join("docs/plans/x/w.md");
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, PLAN).await.unwrap();
        stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        let worker = Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            Arc::new(|_: &str, _| {}),
        );
        // the edit lands before any watch: the OS will never tell of it
        eitri::fs::write_async(&p, PLAN.replace("Task 1: a", "Task 1: renamed"))
            .await
            .unwrap();
        let mut watch = Watch::start().unwrap();
        watch.follow(&worker).await;
        assert!(
            title(&f.db).await.contains("renamed"),
            "the edit made before the watch began was not seen"
        );
    })
}

/// The hooks' list follows the mirror rows: a mirror adopted outside the worker (`records/adopt`) is listed at the next
/// follow, and gone from it once it is forgotten.
#[test]
fn the_hooks_list_follows_the_mirror_rows() {
    saman::block_on_current(async move {
        let f = fix().await;
        let p = f.root.join("docs/plans/x/w.md");
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, PLAN).await.unwrap();
        let worker = Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            Arc::new(|_: &str, _| {}),
        );
        let list = async || -> Vec<String> {
            let text = eitri::fs::read_to_string_async(stjorn::records::worker::list_file(&f.hub))
                .await
                .unwrap_or_default();
            let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            v["mirrors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect()
        };
        let mut watch = Watch::start().unwrap();
        watch.follow(&worker).await;
        let listed = list().await;
        assert!(listed.is_empty(), "no mirror yet: {listed:?}");
        stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        watch.follow(&worker).await;
        assert_eq!(list().await, [p.to_string_lossy()]);
        mirror::forget(f.mirrors.lane(), &f.db, &p, mirror::DetachWhy::Forgot)
            .await
            .unwrap();
        watch.follow(&worker).await;
        let listed = list().await;
        assert!(listed.is_empty(), "forgotten: {listed:?}");
    })
}

/// A move that the worker did not make (a forget, the follower's pass) put a save beside its file: the user hears of it at
/// the next follow, once.
#[test]
fn a_save_that_another_move_kept_is_told_at_the_next_follow() {
    saman::block_on_current(async move {
        let f = fix().await;
        let p = f.root.join("docs/plans/x/w.md");
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, PLAN).await.unwrap();
        stjorn::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = heard.clone();
        let worker = Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            Arc::new(move |name: &str, body| {
                if name == "notice" {
                    saman::lock(&h).push(body);
                }
            }),
        );
        eitri::fs::write_async(norn::hidden::swap(&p), "my own words")
            .await
            .unwrap();
        mirror::forget(f.mirrors.lane(), &f.db, &p, mirror::DetachWhy::Forgot)
            .await
            .unwrap();
        let mut watch = Watch::start().unwrap();
        watch.follow(&worker).await;
        watch.follow(&worker).await;
        let said = saman::lock(&heard).clone();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0]["key"], "records-save-kept");
    })
}

/// A front in DIR with the graph store, its owners started, and the folders that it reads.
fn hub_in(b: &saman::Blocking, dir: &Path) -> Arc<crate::front::Front> {
    for sub in ["hub", "home", "config", "org/docs/plans/x"] {
        eitri::fs::create_dir_all(b, dir.join(sub)).unwrap();
    }
    let front = Arc::new(crate::runner::effects::tests::graph_front_in(b, dir));
    front.start_owners();
    front
}

/// The deny file of DIR with TEXT, in force in FRONT.
fn deny_file(b: &saman::Blocking, dir: &Path, front: &crate::front::Front, text: &str) {
    let config = dir.join("config");
    eitri::replace_file(b, &config.join(norn::deny::DENY_FILE), text.as_bytes()).unwrap();
    let list = norn::deny::DenyList::load(b, &dir.join("home"), &config);
    front.tools.graph().unwrap().deny.set(Arc::new(list));
}

/// How many live tasks hold the user's own words.
async fn own_words(db: &norn::store::CoordDb) -> i64 {
    db.read(|c| {
        Ok(c.query_row(
            "select count(*) from entity where kind = 'task' and retired_tx is null \
             and body like '%my own words%'",
            [],
            |r| r.get(0),
        )?)
    })
    .await
    .unwrap()
}

/// The mirrors' task itself hears that another list is in force: an edit that waited reaches its record with no word of
/// the OS and no other change of the hub.
#[test]
fn the_mirrors_task_hears_another_deny_list() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let front = hub_in(b, dir.path());
            let dirs = crate::graph::StoreDirs {
                home: dir.path().join("home"),
                config: dir.path().join("config"),
                hub: dir.path().join("hub"),
                checkpoints: laekr::snapshot::Checkpoints::unguarded(
                    dir.path().join("hub").join("checkpoints"),
                ),
            };
            assert!(front.dirs.set(dirs).is_ok());
            let db = front.writer.db.clone();
            let org = dir.path().join("org");
            let p = org.join("docs/plans/x/w.md");
            eitri::fs::write(b, &p, PLAN).unwrap();
            let (lane, one) = (front.records().lane(), std::slice::from_ref(&p));
            let r = stjorn::records::adopt::adopt(lane, &db, &org, one, false, false);
            assert!(r.await.unwrap().problems.is_empty());
            // the edit comes before the task's watch, so the OS never tells of it
            deny_file(b, dir.path(), &front, "{not json");
            eitri::fs::write(b, &p, PLAN.replace("- [ ] x", "- [ ] x, my own words")).unwrap();

            let out = Arc::new(crate::conn::Outbox::new(1));
            front.editors.subscribe(1, out.clone());
            let next_move = async || {
                loop {
                    let line = out.next().await.expect("the connection is open");
                    out.written(line.len());
                    if line.contains("mirror-state") {
                        return;
                    }
                }
            };
            let user = async {
                // the task's start looks at the mirror two times: from its row, then as the folder's watch begins
                next_move().await;
                next_move().await;
                assert_eq!(own_words(&db).await, 0);
                deny_file(b, dir.path(), &front, r#"{"version": 1, "entries": []}"#);
                while own_words(&db).await == 0 {
                    next_move().await;
                }
            };
            let bound = std::time::Duration::from_secs(20);
            tokio::select! {
                () = run(front.clone()) => panic!("the mirrors' task ended"),
                r = crate::clock::real_timeout(bound, user) => {
                    assert!(r.is_ok(), "the task did not look at the mirror again");
                }
            }
            front.end_now().await;
        })
    })
    .unwrap();
}

/// While the deny file has a problem every mirror waits.  Another list in force makes the mirrors' task look at each one:
/// first its file (the newer bytes of a held mirror are taken, which a change of its records alone does not do), then its
/// records; and what has no mirror yet, a decision made in that time, gets its file.
#[test]
fn another_deny_list_in_force_looks_at_every_mirror() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let front = hub_in(b, dir.path());
            let (db, records) = (front.writer.db.clone(), front.records().clone());
            let org = dir.path().join("org");
            let (clean, held) = (
                org.join("docs/plans/x/clean.md"),
                org.join("docs/plans/x/held.md"),
            );
            for p in [&clean, &held] {
                eitri::fs::write(b, p, PLAN).unwrap();
                let one = std::slice::from_ref(p);
                let r = stjorn::records::adopt::adopt(records.lane(), &db, &org, one, false, false);
                assert!(r.await.unwrap().problems.is_empty());
            }
            let worker = Worker::start(
                records.clone(),
                db.clone(),
                dir.path().join("hub"),
                Arc::new(|_: &str, _| {}),
            );
            // a text that does not parse is held
            let unknown = PLAN.replace("- [ ] x", "**Status:** wibble\n\n- [ ] x");
            eitri::fs::write(b, &held, unknown).unwrap();
            send_seen(&worker, vec![held.clone()]).await;
            let s = mirror::state(&db, &held).await.unwrap().unwrap();
            assert_eq!(s.reason(), Some("parse"), "{s:?}");

            // the folder is watched before: a watch that begins looks at every mirror of its folder by itself
            let mut watch = Watch::start().unwrap();
            watch.follow(&worker).await;
            let mut lists = front.tools.graph().unwrap().deny.words();
            deny_file(b, dir.path(), &front, "{not json");
            for p in [&clean, &held] {
                eitri::fs::write(b, p, PLAN.replace("- [ ] x", "- [ ] x, my own words")).unwrap();
            }
            send_seen(&worker, vec![clean.clone(), held.clone()]).await;
            db.write(
                urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test"),
                |tx| {
                    let d = norn::write::decisions::Decide {
                        kind: "build".into(),
                        subject: "Warm targets".into(),
                        reason: Some("A warm target builds fast.".into()),
                        author: "ext:claude:42-abcdef".into(),
                        ..Default::default()
                    };
                    norn::write::decisions::decide(tx, d, 1000.0)?;
                    Ok(())
                },
            )
            .await
            .unwrap();
            stjorn::records::pass(&*front).await;
            let decision = org.join("docs/decisions/org/0001-warm-targets.md");
            assert!(!eitri::fs::present_async(&decision).await);
            assert_eq!(own_words(&db).await, 0);

            lists.mark_unchanged();
            deny_file(b, dir.path(), &front, r#"{"version": 1, "entries": []}"#);
            assert!(lists.has_changed().unwrap(), "the task is told");
            on_list(&*front, &worker, &mut watch).await;
            assert_eq!(own_words(&db).await, 2);
            for p in [&clean, &held] {
                let s = mirror::state(&db, p).await.unwrap().unwrap();
                assert_eq!(s.word(), "clean", "{s:?}");
            }
            assert!(eitri::fs::present_async(&decision).await);
            front.end_now().await;
        })
    })
    .unwrap();
}

/// The deny file has a problem as the hub starts, so the text that an older hub left in the swap file of an ended mirror
/// waits.  The repaired list is an event: the text goes to a save file then, and the user is told, with no new start.
#[test]
fn a_repaired_deny_list_looks_at_the_ended_mirrors() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let front = hub_in(b, dir.path());
            let (db, records) = (front.writer.db.clone(), front.records().clone());
            let org = dir.path().join("org");
            let p = org.join("docs/plans/x/w.md");
            eitri::fs::write(b, &p, PLAN).unwrap();
            let (lane, one) = (records.lane(), std::slice::from_ref(&p));
            let r = stjorn::records::adopt::adopt(lane, &db, &org, one, false, false);
            assert!(r.await.unwrap().problems.is_empty());
            mirror::forget(lane, &db, &p, mirror::DetachWhy::Forgot)
                .await
                .unwrap();
            let (swap, save) = (norn::hidden::swap(&p), norn::hidden::save(&p, 1));
            eitri::fs::write(b, &swap, "my own words").unwrap();

            let heard = Arc::new(Mutex::new(0));
            let h = heard.clone();
            let worker = Worker::start(
                records.clone(),
                db.clone(),
                dir.path().join("hub"),
                Arc::new(move |name: &str, _| {
                    *saman::lock(&h) += usize::from(name == "notice");
                }),
            );
            deny_file(b, dir.path(), &front, "{not json");
            worker.restart().await.unwrap();
            assert!(eitri::fs::present(b, &swap), "it waits");

            deny_file(b, dir.path(), &front, r#"{"version": 1, "entries": []}"#);
            let mut watch = Watch::start().unwrap();
            on_list(&*front, &worker, &mut watch).await;
            assert!(!eitri::fs::present(b, &swap), "it does not wait any more");
            assert_eq!(eitri::fs::read_to_string(b, &save).unwrap(), "my own words");
            assert_eq!(*saman::lock(&heard), 1);
            front.end_now().await;
        })
    })
    .unwrap();
}

/// A rescan names every mirror; a file event names only the mirrors among its paths (a swap file is none).
#[test]
fn a_rescan_names_every_mirror_and_an_event_only_its_own() {
    let (a, b) = (PathBuf::from("/o/docs/a.md"), PathBuf::from("/o/docs/b.md"));
    let live = [a.clone(), b.clone()];
    assert_eq!(hits(Seen::Rescan, &live), live);
    assert_eq!(
        hits(
            Seen::Files(vec![PathBuf::from("/o/docs/.a.md.mirror-swap"), b.clone()]),
            &live
        ),
        [b]
    );
}
