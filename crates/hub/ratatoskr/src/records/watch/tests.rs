//! The mirrors' OS watch: a hand edit of a mirror reaches its records from the OS's word alone, with no poll.
//! test-pattern: D (a temp org folder and work.db, the real OS watch on its folder).

use super::*;
use std::sync::Mutex;

/// [`stjorn::records::fixture::fix`] from async code: one blocking hop.
async fn fix() -> stjorn::records::fixture::Fix {
    crate::clock::blocking(stjorn::records::fixture::fix)
        .await
        .unwrap()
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
