//! The files that are there and cannot be read (`src/unread.rs`): a pass, a save and a worktree's diff keep their rows and
//! name them; a read that succeeds, or a file that is gone, takes them out.
//!
//! test-pattern: pure (D): git runs to its exit in the checkout, the store thread answers in order, and the tests change the
//! permissions between two steps.

use crate::exact::Repo;
use crate::saves::{blob_of, put, save};
use hrafn::door::GixDoor;
use hrafn::overlay::{Cx, recheck, rediff, seed};
use hrafn::state::{self, Cause, Pass};
use hrafn::{Config, DoorKind, Found, GitCli, Unread, View};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn mode(b: &saman::Blocking, path: &Path, bits: u32) {
    eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(bits)).unwrap();
}

/// PATH, a file or a folder, closed to this process. False where no permission stops it (a root with every capability):
/// the row can prove nothing there.
#[must_use]
fn close(b: &saman::Blocking, path: &Path) -> bool {
    mode(b, path, 0o000);
    let open = eitri::fs::read(b, path).is_ok() || eitri::fs::read_dir(b, path).is_ok();
    if open {
        tracing::warn!("this process reads every file: the row is skipped");
    }
    !open
}

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("a/one.el", b"(defun one () \"The first.\" 1)\n"),
        ("a/two.el", b"(defun two () \"The second.\" 2)\n"),
        ("top.el", b"(defun top () \"The top.\" 3)\n"),
    ]
}

/// What the hub's listing finds in R's checkout now.
fn found(b: &saman::Blocking, r: &Repo) -> Found {
    hrafn::files::list_with(
        b,
        &r.root,
        &GitCli,
        &Config::default(),
        &|_: &saman::Blocking, _: &str| true,
        hrafn::chunk::Kinds::opened(),
        &mut Default::default(),
    )
    .unwrap()
}

/// Tier 1's pass over FOUND, whose listing began at the watcher's sequence MARK.
async fn pass(r: &Repo, found: Found, mark: u64) {
    let root = r.root.clone();
    let read = hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p)));
    let pass = Pass {
        cause: Cause::Edit,
        head: None,
        at: 0,
        mark,
        served: state::ticket(&r.store).await.unwrap(),
    };
    state::apply(&r.store, Ok(found), &read, &[], &pass)
        .await
        .unwrap();
}

/// ROWS as the paths and the words of their reasons.
fn words(rows: &[(String, Unread)]) -> Vec<(String, &'static str)> {
    rows.iter()
        .map(|(p, why)| (p.clone(), why.as_str()))
        .collect()
}

async fn unread(r: &Repo) -> Vec<(String, &'static str)> {
    words(&r.store.unread(View::Base).await.unwrap())
}

fn denied(path: &str) -> Vec<(String, &'static str)> {
    vec![(path.to_string(), "denied")]
}

/// Whether a query finds the files that R's store names as they were.
async fn still(b: &saman::Blocking, r: &Repo) -> bool {
    let (rows, _) = r.store.unread_first(View::Base).await.unwrap();
    hrafn::unread::all_still(b, &r.root, &rows)
}

/// The listing names the file, the pass keeps its row, and then nothing differs any more: no pass runs for it again. When
/// it can be read, the diff names it, also with the bytes that its row has.
#[test]
fn a_pass_keeps_the_row_of_a_file_that_cannot_be_read() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let old = r.snap().await.get("top.el").unwrap().blob.clone();
            let top = r.root.join("top.el");
            if !close(b, &top) {
                return;
            }
            let now = found(b, &r);
            assert_eq!(words(&now.unread), denied("top.el"));
            assert_eq!(now.files.len(), 2, "{now:?}");
            let differ = hrafn::fresh::diff(&r.store, &now, 100).await.unwrap();
            assert_eq!(
                (differ.changed, differ.gone),
                (vec!["top.el".into()], vec![])
            );
            pass(&r, now.clone(), u64::MAX).await;
            assert_eq!(unread(&r).await, denied("top.el"));
            assert_eq!(
                r.snap().await.get("top.el").expect("its row stays").blob,
                old
            );
            let differ = hrafn::fresh::diff(&r.store, &now, 100).await.unwrap();
            assert!(differ.is_empty(), "{differ:?}");
            assert!(still(b, &r).await);

            mode(b, &top, 0o644);
            assert!(!still(b, &r).await);
            let now = found(b, &r);
            let differ = hrafn::fresh::diff(&r.store, &now, 100).await.unwrap();
            assert_eq!(
                differ.changed,
                ["top.el"],
                "the same bytes, and they can be read"
            );
            pass(&r, now, u64::MAX).await;
            assert!(unread(&r).await.is_empty());
        })
    })
    .unwrap()
}

/// A folder that cannot be opened: git's own list still names its files, and each of them is there and not read.
#[test]
fn a_folder_that_cannot_be_opened_deletes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let folder = r.root.join("a");
            if !close(b, &folder) {
                return;
            }
            let now = found(b, &r);
            let both = [denied("a/one.el"), denied("a/two.el")].concat();
            assert_eq!(words(&now.unread), both);
            pass(&r, now, u64::MAX).await;
            assert_eq!(unread(&r).await, both);
            assert!(still(b, &r).await);
            mode(b, &folder, 0o755);
            assert!(!still(b, &r).await, "the folder can be opened again");
            assert!(r.snap().await.get("a/one.el").is_some());
            assert!(r.snap().await.get("a/two.el").is_some());
        })
    })
    .unwrap()
}

/// The listing read the file and the pass cannot: the pass says so itself. A file that is gone by then loses its row.
#[test]
fn a_read_that_fails_in_the_pass_is_no_deletion() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            put(b, &r.root, "a/one.el", b"(defun one () \"New.\" 1)\n");
            put(b, &r.root, "a/two.el", b"(defun two () \"New.\" 2)\n");
            let now = found(b, &r);
            let read = hrafn::read_with(|_, p| {
                Err(std::io::Error::from(match p {
                    "a/one.el" => std::io::ErrorKind::PermissionDenied,
                    _ => std::io::ErrorKind::NotFound,
                }))
            });
            let pass = Pass {
                cause: Cause::Edit,
                head: None,
                at: 0,
                mark: u64::MAX,
                served: 0,
            };
            state::apply(&r.store, Ok(now), &read, &[], &pass)
                .await
                .unwrap();
            assert_eq!(unread(&r).await, denied("a/one.el"));
            assert!(r.snap().await.get("a/one.el").is_some());
            assert!(r.snap().await.get("a/two.el").is_none());
        })
    })
    .unwrap()
}

/// A save of a file that cannot be read is done with no pass, and keeps the row. The next save that can read it, with the
/// same bytes or with others, or that finds it gone, takes it out.
#[test]
fn a_save_says_that_a_file_cannot_be_read_and_that_it_can_again() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let top = r.root.join("top.el");
            let old = blob_of(b, &r.root, "top.el");
            let row = async || r.snap().await.get("top.el").map(|e| e.blob.clone());
            if !close(b, &top) {
                return;
            }
            let s = save(&r, &[("top.el", 1)]).await;
            assert_eq!((s.fast, s.to_pass), (vec!["top.el".into()], vec![]));
            assert_eq!(unread(&r).await, denied("top.el"));
            assert_eq!(row().await, Some(old.clone()));

            mode(b, &top, 0o644);
            save(&r, &[("top.el", 2)]).await;
            assert!(unread(&r).await.is_empty(), "the same bytes");
            assert_eq!(row().await, Some(old));

            assert!(close(b, &top));
            save(&r, &[("top.el", 3)]).await;
            assert_eq!(unread(&r).await, denied("top.el"));
            mode(b, &top, 0o644);
            put(b, &r.root, "top.el", b"(defun top () \"Other bytes.\" 3)\n");
            save(&r, &[("top.el", 4)]).await;
            assert!(unread(&r).await.is_empty(), "other bytes");
            assert_eq!(row().await, Some(blob_of(b, &r.root, "top.el")));

            assert!(close(b, &top));
            save(&r, &[("top.el", 5)]).await;
            assert_eq!(unread(&r).await, denied("top.el"));
            eitri::fs::remove_file(b, &top).unwrap();
            save(&r, &[("top.el", 6)]).await;
            assert!(unread(&r).await.is_empty(), "gone");
            assert_eq!(row().await, None);
        })
    })
    .unwrap()
}

/// A pass whose listing began before a save does not undo what the save found: neither that the file cannot be read, nor
/// that it can.
#[test]
fn what_a_save_found_stands_against_an_older_listing() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let top = r.root.join("top.el");
            let readable = found(b, &r);
            if !close(b, &top) {
                return;
            }
            let closed = found(b, &r);
            save(&r, &[("top.el", 5)]).await;
            pass(&r, readable, 4).await;
            assert_eq!(unread(&r).await, denied("top.el"));

            mode(b, &top, 0o644);
            put(b, &r.root, "top.el", b"(defun top () \"Other bytes.\" 3)\n");
            save(&r, &[("top.el", 6)]).await;
            pass(&r, closed, 5).await;
            assert!(unread(&r).await.is_empty());
        })
    })
    .unwrap()
}

/// A worktree's file that cannot be read keeps what the tree had, in a seed, a re-diff and a re-check, and is named as the
/// tree's own; the main checkout's answers do not name it.
#[test]
fn a_worktree_keeps_and_names_its_own_file_that_cannot_be_read() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let dir = tempfile::tempdir_in(
                eitri::fs::canonicalize_async(&std::env::temp_dir())
                    .await
                    .unwrap(),
            )
            .unwrap();
            let t: PathBuf = dir.path().join("t");
            crate::saves::git(
                b,
                &r.root,
                &["worktree", "add", "-q", "-b", "t", t.to_str().unwrap()],
            );
            let git_dir = r.root.join(".git/worktrees/t");
            let tree = r
                .store
                .tree_open(
                    "wt-t",
                    t.to_str().unwrap(),
                    git_dir.to_str().unwrap(),
                    DoorKind::Gix,
                )
                .await
                .unwrap();
            let view = View::Tree(tree);
            let (config, repo) = (Config::default(), Default::default());
            let cx = Cx {
                store: &r.store,
                tree,
                root: &t,
                door: Arc::new(GixDoor),
                config: &config,
                repo: &repo,
                allow: Arc::new(|_: &saman::Blocking, _: &str| true),
            };
            let blob = async |p: &str| {
                let snap = r.store.snapshot(view).await.unwrap();
                snap.get(p).map(|e| e.blob.clone())
            };
            put(b, &t, "top.el", b"(defun top () \"The tree's.\" 3)\n");
            seed(&cx).await.unwrap();
            let own = blob_of(b, &t, "top.el");
            assert_eq!(blob("top.el").await, Some(own.clone()));

            let top = t.join("top.el");
            if !close(b, &top) {
                return;
            }
            for by in ["a re-check", "a re-diff", "a seed"] {
                match by {
                    "a re-check" => recheck(&cx, &["top.el".into()]).await.unwrap(),
                    "a re-diff" => rediff(&cx).await.unwrap(),
                    _ => seed(&cx).await.unwrap(),
                };
                assert_eq!(blob("top.el").await, Some(own.clone()), "{by}");
                assert_eq!(
                    words(&r.store.unread(view).await.unwrap()),
                    denied("top.el"),
                    "{by}"
                );
                assert!(unread(&r).await.is_empty(), "{by}");
            }
            // a re-check of another file says nothing of this one
            recheck(&cx, &["a/one.el".into()]).await.unwrap();
            assert_eq!(
                words(&r.store.unread(view).await.unwrap()),
                denied("top.el")
            );

            mode(b, &top, 0o644);
            recheck(&cx, &["top.el".into()]).await.unwrap();
            assert!(r.store.unread(view).await.unwrap().is_empty());
        })
    })
    .unwrap()
}
