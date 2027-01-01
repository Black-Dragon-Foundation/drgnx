//! What only Linux shows of a real watcher: its threads under `/proc`, and what the kernel tells of moved folders and of
//! folders that the rules let in.

use super::*;
use crate::support::platform::proc;

/// How many threads of this process are named NAME.
fn threads_named(b: &saman::Blocking, name: &str) -> usize {
    eitri::fs::read_dir(b, proc("self/task"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|t| {
            eitri::fs::read_to_string(b, t.path().join("comm")).is_ok_and(|c| c.trim_end() == name)
        })
        .count()
}

/// Pattern D. Stop works from every state: the reader thread of a real watcher's stream ends when the project closes.
/// Close ends the watcher (`Watch::end` drops the stream's sender), the reader wakes on the disconnect and exits; no
/// thread is left, and nothing joins it. A watcher that keeps its own sender (a test's double) is not the production
/// path: its reader ends at its next event, which finds the project ended, and holds the project only for the length of
/// one event, so it keeps nothing alive.
#[test]
fn the_reader_thread_of_a_real_watcher_ends_after_close() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, _trees) = with_trees(b, 0).await;
            let before = threads_named(b, "search:watch");
            let w = Arc::new(hrafn::ProjectWatch::new({
                let common = p.root().join(".git");
                move || hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
            }));
            w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
            p.watch(b, w);
            assert_eq!(
                threads_named(b, "search:watch"),
                before + 1,
                "the project reads the stream on one thread"
            );
            p.close().await;
            skuld::wait_until("the reader thread ends", 10, || {
                (threads_named(b, "search:watch") == before).then_some(())
            });
        })
    })
    .unwrap();
}

/// The project P watched by the real watcher.
fn really_watched(b: &saman::Blocking, p: &Project) {
    let w = Arc::new(hrafn::ProjectWatch::new({
        let common = p.root().join(".git");
        move || hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
    }));
    w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
    p.watch(b, w);
}

/// Pattern D. A folder that moves out of the project takes its files with it: the kernel tells of the folder alone, neither
/// the commit nor git's index moves, and the answer after it has no file at the old place (their rows stayed, and the answer
/// was exact). Out of the project, because files at a new place in it would start a pass over everything.
#[test]
fn a_folder_that_moves_leaves_no_file_at_its_old_place() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            really_watched(b, &p);
            let first = p.view_for(&f.root, false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            eitri::fs::rename(b, f.root.join("core"), f.root.with_file_name("taken")).unwrap();
            let v = p.view_for(&f.root, false).await.unwrap();
            let paths: Vec<String> = p
                .store()
                .handle()
                .read(|c| {
                    let mut st = c.prepare("select path from file where tree = 0 order by path")?;
                    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            assert!(
                !paths.iter().any(|p| p.starts_with("core/")),
                "the old place: {paths:?}"
            );
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree: each file of the old place is gone from the worktree's view.
#[test]
fn a_worktrees_folder_that_moves_leaves_no_file_at_its_old_place() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            really_watched(b, &p);
            let key = seeded(&p, &trees[0]).await;
            assert!(tree_live(&p, &key).await.watched);
            let first = p.view_for(&trees[0], false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            eitri::fs::rename(b, trees[0].join("core"), trees[0].join("moved")).unwrap();
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            let rows = tree_rows(&p, &key).await;
            let at = |dir: &str, there: bool| {
                rows.iter()
                    .filter(|(p, blob)| p.starts_with(dir) && blob.is_some() == there)
                    .count()
            };
            assert_eq!(at("moved/", true), 3, "the new place: {rows:?}");
            assert_eq!(at("core/", false), 3, "the old place: {rows:?}");
        })
    })
    .unwrap()
}

/// The paths that the view of V shows: the base's rows with the tree's own over them.
async fn shown(p: &Project, v: &muninn::search::project::ViewOf) -> Vec<String> {
    let tree = v.view.tree();
    p.store()
        .handle()
        .read(move |c| {
            let mut st = c.prepare(
                "select path from file f where tree in (0, ?1) and blob is not null
                   and (tree = ?1 or not exists (select 1 from file t where t.tree = ?1 and t.path = f.path))
                 order by path",
            )?;
            Ok(st
                .query_map([tree], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// Git ignored the folder `gen` of the checkout at ROOT when it joined the watch, by the rules in RULES. The rules let the
/// folder in: the next answer has its file, and a save in the folder after it is in the answer after that (the folder had no
/// watch, so no event told of that save, and the answer was exact).
async fn a_folder_that_the_rules_let_in(
    b: &saman::Blocking,
    p: &Project,
    root: &Path,
    rules: &Path,
) {
    eitri::fs::write(b, rules, "gen/\n").unwrap();
    edit_new(b, root, "gen/first.el", "first-made-fn");
    really_watched(b, p);
    // a worktree is seeded, joins the watch and is exact
    p.view_for(root, false).await.unwrap();
    p.settle_trees().await;
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    assert!(!shown(p, &v).await.contains(&"gen/first.el".to_string()));
    eitri::fs::write(b, rules, "").unwrap();
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    let paths = shown(p, &v).await;
    assert!(paths.contains(&"gen/first.el".to_string()), "{paths:?}");
    edit(b, root, "gen/second.el", "second-made-fn");
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    let paths = shown(p, &v).await;
    assert!(paths.contains(&"gen/second.el".to_string()), "{paths:?}");
}

/// Pattern D. The main checkout's `.gitignore` lets a folder in.
#[test]
fn a_folder_that_gitignore_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let rules = f.root.join(".gitignore");
            a_folder_that_the_rules_let_in(b, &p, &f.root, &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The repository's own exclude file lets a folder in: it is no file of a checkout, and it counts for each one.
#[test]
fn a_folder_that_the_exclude_file_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let rules = f.root.join(".git/info/exclude");
            a_folder_that_the_rules_let_in(b, &p, &f.root, &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree, by its own `.gitignore`.
#[test]
fn a_worktrees_folder_that_gitignore_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let rules = trees[0].join(".gitignore");
            a_folder_that_the_rules_let_in(b, &p, &trees[0], &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree, by the exclude file of the common git folder.
#[test]
fn a_worktrees_folder_that_the_exclude_file_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            let rules = f.root.join(".git/info/exclude");
            a_folder_that_the_rules_let_in(b, &p, &trees[0], &rules).await;
        })
    })
    .unwrap()
}
