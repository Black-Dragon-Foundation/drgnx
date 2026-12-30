//! Tier 1's state (`hrafn::state`, Hrafn batch 5): the dirty set, the pass, fresh and the skipped keys, each a query over
//! the code store with tier 1 its one writer.
//!
//! test-pattern: pure (D): no clock (every time is an argument, in milliseconds) and no timing; the store thread answers
//! in order. The cancelled pass is a future dropped after a counted number of polls, so the cut falls between two of
//! its awaits, as a kill between two transactions does.

use hrafn::snapshot::Change;
use hrafn::state::{self, Cause, DirtyRow, Due, FailKind, IndexState, Pass, Settle, SkipReason};
use hrafn::{Class, CodeStore, KeyKind, Lang, Listed, VectorCache, lag, missing, missing_of};
use sha2::Digest;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

const FP: &str = "5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed5eed";
const FP2: &str = "0ddc0ffee0ddc0ffee0ddc0ffee0ddc0ffee0ddc0ffee0ddc0ffee0ddc0ffee0";
const DIMS: usize = 4;
/// A time well after the epoch, in milliseconds.
const T0: i64 = 1_800_000_000_000;
const SETTLE: Settle = Settle {
    save: Duration::from_millis(100),
    git: Duration::from_secs(2),
};

fn el(path: &str, blob: &str) -> Listed {
    Listed {
        path: path.into(),
        blob: blob.into(),
        class: Class::Code,
        lang: Lang::parse("elisp"),
        generated: false,
        embed: true,
        size: 1,
        digest: None,
        parsed: true,
    }
}

fn text(path: &str, n: u32) -> String {
    let name = path.trim_end_matches(".el").replace('/', "-");
    format!(";;; {path}\n(defun {name}-run () \"Run {name}, version {n}.\" {n})\n")
}

/// The files' bytes by path.
struct Tree {
    files: Mutex<HashMap<String, String>>,
}

impl Tree {
    fn new() -> Arc<Tree> {
        Arc::new(Tree {
            files: Mutex::new(HashMap::new()),
        })
    }

    /// The pass's reader of this tree.
    fn reader(self: &Arc<Self>) -> hrafn::ReadFile {
        let tree = Arc::clone(self);
        hrafn::read_with(move |_, p| tree.read(p))
    }

    /// PATH at version N; its listed row (the blob names the version).
    fn put(&self, path: &str, n: u32) -> Listed {
        saman::lock(&self.files).insert(path.into(), text(path, n));
        el(path, &format!("{path}@{n}"))
    }

    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        saman::lock(&self.files)
            .get(path)
            .map(|t| t.clone().into_bytes())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    s: CodeStore,
    c: VectorCache,
    c2: VectorCache,
}

async fn store() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    eitri::fs::create_dir_all_async(dir.path().join("code"))
        .await
        .unwrap();
    let s = crate::open_store_on(&dir.path().join("code/a.db"))
        .await
        .unwrap();
    let c = crate::open_writer_on(&dir.path().join("vectors"), FP, "{}")
        .await
        .unwrap();
    let c2 = crate::open_writer_on(&dir.path().join("vectors"), FP2, "{}")
        .await
        .unwrap();
    Fx {
        _dir: dir,
        s,
        c,
        c2,
    }
}

fn pass(cause: Cause, at: i64) -> Pass {
    Pass {
        cause,
        head: Some("head".into()),
        at,
        mark: u64::MAX,
        served: 0,
    }
}

/// P with a ticket of now: its listing begins after every mark the store S has.
async fn listed_now(s: &hrafn::CodeStore, p: &Pass) -> Pass {
    Pass {
        served: state::ticket(s).await.unwrap(),
        ..p.clone()
    }
}

async fn apply(fx: &Fx, tree: &Arc<Tree>, listed: &[Listed], p: &Pass) -> hrafn::Refresh {
    state::apply(
        &fx.s,
        Ok(listed.to_vec()),
        &tree.reader(),
        &[&fx.c, &fx.c2],
        &listed_now(&fx.s, p).await,
    )
    .await
    .unwrap()
}

/// A unit vector for every key CACHE lacks of PATH's file.
async fn fill(fx: &Fx, cache: &VectorCache, path: &str) {
    let keys = missing_of(&fx.s, cache, 1000, false, &[path.to_string()])
        .await
        .unwrap();
    for kind in [KeyKind::Chunk, KeyKind::Path] {
        let rows: Vec<([u8; 32], Vec<f32>)> = keys
            .iter()
            .filter(|(k, _, _)| *k == kind)
            .map(|(_, k, _)| (*k, vec![0.5; DIMS]))
            .collect();
        if !rows.is_empty() {
            cache.put(kind, DIMS as u32, &rows).await.unwrap();
        }
    }
}

fn paths(rows: &[DirtyRow]) -> Vec<String> {
    rows.iter().map(|r| r.path.clone()).collect()
}

/// F1a. A pass that fails (its file list could not be read) leaves the dirty set as it was, and says why and when it
/// tries again: nothing is taken before it is served.
#[test]
fn f1a_a_failed_pass_leaves_its_files_dirty() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let first = vec![tree.put("a.el", 1)];
        apply(&fx, &tree, &first, &pass(Cause::Startup, T0)).await;
        state::mark_dirty(&fx.s, &["a.el".into()], Cause::Edit, T0 + 10)
            .await
            .unwrap();
        let failed = state::apply(
            &fx.s,
            Err::<hrafn::Found, _>(io::Error::other("git is not there")),
            &tree.reader(),
            &[&fx.c],
            &pass(Cause::Edit, T0 + 200),
        )
        .await;
        assert!(failed.is_err(), "{failed:?}");
        let dirty = state::dirty(&fx.s).await.unwrap();
        assert_eq!(paths(&dirty), ["a.el"], "the save is still dirty");
        assert_eq!(dirty[0].cause, Cause::Edit);
        match state::index_state(&fx.s).await.unwrap() {
            IndexState::Failed { failure, retry_at } => {
                assert_eq!(failure.kind, FailKind::List);
                assert!(failure.detail.contains("git is not there"), "{failure:?}");
                assert_eq!((failure.count, retry_at), (1, T0 + 200 + 30_000));
            }
            other => panic!("the pass says it failed: {other:?}"),
        }
    })
}

/// A pass at AT whose listing, begun at the ticket SERVED, could not be read.
async fn listing_fails(s: &CodeStore, tree: &Arc<Tree>, at: i64, served: i64) {
    let failed = state::apply(
        s,
        Err::<hrafn::Found, _>(io::Error::other("no listing")),
        &tree.reader(),
        &[],
        &Pass {
            served,
            ..pass(Cause::Startup, at)
        },
    )
    .await;
    assert!(failed.is_err(), "{failed:?}");
}

/// The failures in a row and the time of the next try.
async fn failed_at(s: &CodeStore) -> (u32, i64) {
    match state::index_state(s).await.unwrap() {
        IndexState::Failed { failure, retry_at } => (failure.count, retry_at),
        other => panic!("the pass failed: {other:?}"),
    }
}

/// Each failure in a row doubles the wait, up to 10 minutes, also when a store failure comes after the pass began to
/// write. A pass that succeeds ends the row.
#[test]
fn the_retry_of_a_pass_that_keeps_failing_waits_longer_each_time() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let mut now = T0;
        for (i, wait) in [30, 60, 120, 240, 480, 600, 600].into_iter().enumerate() {
            let p = pass(Cause::Startup, now);
            if i % 2 == 0 {
                listing_fails(&fx.s, &tree, now, 0).await;
            } else {
                let failed = Change::PassFailed {
                    pass: p.clone(),
                    kind: FailKind::Store,
                    detail: "the disk is full".into(),
                };
                for change in [Change::BeginPass(p), failed] {
                    fx.s.apply(vec![change]).await.unwrap().outcomes().unwrap();
                }
            }
            let next = now + wait * 1000;
            let count = u32::try_from(i).unwrap() + 1;
            assert_eq!(failed_at(&fx.s).await, (count, next));
            let due = async |at| state::due(&fx.s, at, &SETTLE, false).await.unwrap();
            assert_eq!(due(next - 1).await, None, "not before its time");
            assert_eq!(due(next).await, Some(Due::All(Cause::Startup)));
            now = next;
        }
        apply(&fx, &tree, &[tree.put("a.el", 1)], &pass(Cause::Edit, now)).await;
        assert_eq!(state::index_state(&fx.s).await.unwrap(), IndexState::Idle);
        listing_fails(&fx.s, &tree, now, 0).await;
        assert_eq!(failed_at(&fx.s).await, (1, now + 30_000));
    })
}

/// A save that a failed pass did not see ends the wait once it has settled, though it came before the pass failed. A save
/// that the pass saw does not: it was there when the pass failed.
#[test]
fn a_save_ends_the_wait_of_a_failed_pass() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let save = async |path: &str, at| {
            state::mark_dirty(&fx.s, &[path.to_owned()], Cause::Edit, at)
                .await
                .unwrap();
        };
        let due = async |at| state::due(&fx.s, at, &SETTLE, false).await.unwrap();
        let due_in = async |at| state::due_in(&fx.s, at, &SETTLE, false).await.unwrap();
        save("seen.el", T0).await;
        let served = state::ticket(&fx.s).await.unwrap();
        listing_fails(&fx.s, &tree, T0 + 500, served).await;
        assert_eq!(due(T0 + 1000).await, None, "nothing is new");
        assert_eq!(due_in(T0 + 1000).await, Some(29_500));
        // the listing of the next pass has begun, and has not seen this one
        save("a.el", T0 + 1000).await;
        listing_fails(&fx.s, &tree, T0 + 1050, served).await;
        assert_eq!(due(T0 + 1099).await, None, "the save has not settled");
        assert_eq!(due_in(T0 + 1060).await, Some(40));
        assert_eq!(due(T0 + 1100).await, Some(Due::All(Cause::Startup)));
        assert_eq!(due_in(T0 + 1100).await, Some(0));
        assert_eq!(failed_at(&fx.s).await.0, 2, "the wait ended, not the count");
    })
}

/// A git change that came while the listing of a pass failed is still due by its own rule, at once and with its cause.
#[test]
fn a_git_change_during_a_pass_that_fails_is_not_lost() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let served = state::ticket(&fx.s).await.unwrap();
        state::mark_due(&fx.s, Cause::Git, T0).await.unwrap();
        listing_fails(&fx.s, &tree, T0 + 10, served).await;
        assert_eq!(
            state::due(&fx.s, T0 + 2000, &SETTLE, false).await.unwrap(),
            Some(Due::All(Cause::Git))
        );
        // the pass that served the change and failed has it no more: it is that pass's retry
        let served = state::ticket(&fx.s).await.unwrap();
        listing_fails(&fx.s, &tree, T0 + 3000, served).await;
        assert_eq!(failed_at(&fx.s).await, (1, T0 + 33_000));
    })
}

/// F1b. A change made while the hub was down (one file edited, one gone, one new) is found by the pass that an open makes
/// due, at once; a second open's pass changes nothing.
#[test]
fn f1b_a_change_while_closed_is_found_by_the_startup_pass() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let first = vec![tree.put("a.el", 1), tree.put("b.el", 1)];
        apply(&fx, &tree, &first, &pass(Cause::Startup, T0)).await;
        let now = vec![tree.put("a.el", 2), tree.put("c.el", 1)];
        for (at, changed) in [(T0 + 5, 3), (T0 + 30, 0)] {
            let settle = Settle {
                save: Duration::from_millis(100),
                git: Duration::from_secs(2),
            };
            state::mark_due(&fx.s, Cause::Startup, at).await.unwrap();
            assert_eq!(
                state::due(&fx.s, at, &settle, false).await.unwrap(),
                Some(Due::All(Cause::Startup)),
                "with no quiet period"
            );
            let r = apply(&fx, &tree, &now, &pass(Cause::Startup, at)).await;
            assert_eq!(r.files_changed, changed);
            assert_eq!(
                state::due(&fx.s, at + 10_000, &settle, false)
                    .await
                    .unwrap(),
                None
            );
        }
    })
}

/// F1d. An edit is fresh for each cache on its own: one fingerprint filled leaves it fresh for the other.
#[test]
fn f1d_one_cache_filled_leaves_the_edit_fresh_for_the_other() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1), tree.put("b.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        let edited = vec![tree.put("a.el", 2), tree.put("b.el", 1)];
        apply(&fx, &tree, &edited, &pass(Cause::Edit, T0 + 1000)).await;
        let since = T0;
        assert_eq!(
            state::fresh_of(&fx.s, &fx.c, since).await.unwrap(),
            ["a.el"]
        );
        assert_eq!(
            state::fresh_of(&fx.s, &fx.c2, since).await.unwrap(),
            ["a.el"]
        );
        fill(&fx, &fx.c, "a.el").await;
        assert!(
            state::fresh_of(&fx.s, &fx.c, since)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            state::fresh_of(&fx.s, &fx.c2, since).await.unwrap(),
            ["a.el"],
            "still fresh for the other fingerprint"
        );
    })
}

/// F1e. The pending count is the dirty set's rows, and a pass that wrote them takes them out.
#[test]
fn f1e_the_pending_count_is_the_dirty_rows() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1), tree.put("b.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        state::mark_dirty(&fx.s, &["a.el".into(), "b.el".into()], Cause::Edit, T0 + 5)
            .await
            .unwrap();
        let l = lag(&fx.s, Some(&fx.c), hrafn::View::Base).await.unwrap();
        assert_eq!(l.dirty_files, 2);
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 2), tree.put("b.el", 2)],
            &pass(Cause::Edit, T0 + 200),
        )
        .await;
        let l = lag(&fx.s, Some(&fx.c), hrafn::View::Base).await.unwrap();
        assert_eq!(l.dirty_files, 0);
    })
}

/// F1f. An edit of forty files is forty fresh files: the cause decides, not a count.
#[test]
fn f1f_forty_edited_files_are_all_fresh() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        let names: Vec<String> = (0..40).map(|i| format!("f{i:02}.el")).collect();
        let first: Vec<Listed> = names.iter().map(|n| tree.put(n, 1)).collect();
        apply(&fx, &tree, &first, &pass(Cause::Startup, T0)).await;
        let edited: Vec<Listed> = names.iter().map(|n| tree.put(n, 2)).collect();
        apply(&fx, &tree, &edited, &pass(Cause::Edit, T0 + 1000)).await;
        let fresh: BTreeSet<String> = state::fresh_of(&fx.s, &fx.c, T0)
            .await
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(fresh, names.iter().cloned().collect::<BTreeSet<_>>());
    })
}

/// The cause decides: the files a branch switch wrote are the backlog's, not fresh; and a first build is not either.
#[test]
fn a_git_pass_is_not_fresh() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        assert!(state::fresh_of(&fx.s, &fx.c, T0).await.unwrap().is_empty());
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 2)],
            &pass(Cause::Git, T0 + 1000),
        )
        .await;
        assert!(state::fresh_of(&fx.s, &fx.c, T0).await.unwrap().is_empty());
        // a file an edit's pass wrote, past the window, is not fresh either
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 3)],
            &pass(Cause::Edit, T0 + 2000),
        )
        .await;
        let late = T0 + 2000 + state::FRESH_WINDOW.as_millis() as i64 + 1;
        assert_eq!(state::fresh_of(&fx.s, &fx.c, T0).await.unwrap(), ["a.el"]);
        assert!(
            state::fresh_of(&fx.s, &fx.c, late)
                .await
                .unwrap()
                .is_empty()
        );
    })
}

/// The base's whole state as sets: (path, blob) of the file rows, the `path_key` paths, the chunks' (path, blob).
async fn snapshot(
    s: &CodeStore,
) -> (
    BTreeSet<(String, String)>,
    BTreeSet<String>,
    BTreeSet<(String, String)>,
) {
    s.handle()
        .read(|c| {
            let pairs = |sql: &str| -> urdr::Result<BTreeSet<(String, String)>> {
                let mut st = c.prepare(sql)?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            };
            let files = pairs("select path, blob from file where tree = 0")?;
            let chunks = pairs(
                "select distinct f.path, f.blob from file f join chunk c on c.parse = f.parse where f.tree = 0",
            )?;
            let mut st = c.prepare("select path from path_key")?;
            let keys = st
                .query_map([], |r| r.get(0))?
                .collect::<Result<BTreeSet<String>, _>>()?;
            Ok((files, keys, chunks))
        })
        .await
        .unwrap()
}

/// The path keys the file rows call for: each file's and each of its directories'.
fn keys_for(files: &BTreeSet<(String, String)>) -> BTreeSet<String> {
    let mut want = BTreeSet::new();
    for (p, _) in files {
        for (i, _) in p.match_indices('/') {
            want.insert(p[..=i].to_string());
        }
        want.insert(p.clone());
    }
    want
}

/// F2. A pass cut between any two of its awaits (a kill between two transactions) leaves every file it wrote whole: its
/// row, its chunks and its path keys together, nothing of a file it had not reached, and the pass `Building`. The next
/// pass resumes and ends where an uncut one ends.
#[test]
fn f2_a_pass_cut_midway_leaves_whole_rows_and_resumes() {
    saman::block_on_current(async {
        let names: Vec<String> = (0..150).map(|i| format!("d{}/f{i:03}.el", i % 3)).collect();
        let (tree1, tree2) = (Tree::new(), Tree::new());
        let v1: Vec<Listed> = names.iter().map(|n| tree1.put(n, 1)).collect();
        // the edit: the first half rewritten, the last ten gone
        let v2: Vec<Listed> = names[..140]
            .iter()
            .enumerate()
            .map(|(i, n)| tree2.put(n, if i < 75 { 2 } else { 1 }))
            .collect();
        let clean = {
            let fx = store().await;
            apply(&fx, &tree1, &v1, &pass(Cause::Startup, T0)).await;
            apply(&fx, &tree2, &v2, &pass(Cause::Edit, T0 + 10)).await;
            snapshot(&fx.s).await
        };
        let tree = tree2;
        let mut cut_somewhere = false;
        for polls in [1usize, 2, 3, 5, 8, 13, 21, 34, 55] {
            let fx = store().await;
            apply(&fx, &tree1, &v1, &pass(Cause::Startup, T0)).await;
            let before = snapshot(&fx.s).await;
            let read = tree.reader();
            let caches = [&fx.c];
            let p2 = listed_now(&fx.s, &pass(Cause::Edit, T0 + 10)).await;
            // the pass is dropped at the block's end, as a kill ends it
            let done = {
                let fut = state::apply(&fx.s, Ok(v2.clone()), &read, &caches, &p2);
                let mut fut = std::pin::pin!(fut);
                let mut n = 0;
                std::future::poll_fn(|cx| {
                    n += 1;
                    if n > polls {
                        return Poll::Ready(false);
                    }
                    fut.as_mut().poll(cx).map(|r| {
                        r.unwrap();
                        true
                    })
                })
                .await
            };
            let now = snapshot(&fx.s).await;
            let (files, keys, chunks) = &now;
            assert_eq!(
                *keys,
                keys_for(files),
                "cut after {polls} polls: path keys go with their rows"
            );
            assert!(
                files.iter().all(|f| chunks.contains(f)),
                "cut after {polls} polls: a row without its chunks"
            );
            if !done {
                cut_somewhere = true;
                let st = state::index_state(&fx.s).await.unwrap();
                // a cut after the pass's last transaction (its caches' step still to come) finds it whole and idle
                if now != before && now != clean {
                    assert!(
                        matches!(st, IndexState::Building { .. }),
                        "cut after {polls} polls: the pass resumes ({st:?})"
                    );
                }
            }
            apply(&fx, &tree, &v2, &pass(Cause::Edit, T0 + 20)).await;
            assert_eq!(
                snapshot(&fx.s).await,
                clean,
                "resumed after a cut at {polls} polls"
            );
            assert_eq!(state::index_state(&fx.s).await.unwrap(), IndexState::Idle);
        }
        assert!(cut_somewhere, "some cut fell inside the pass");
    })
}

/// F8. A file written between its listing and tier 1's read is not stored under the listed blob: the bytes read are not
/// the ones listed, so the row is not written and the path stays dirty for the next pass.
#[test]
fn f8_a_file_written_after_its_listing_stays_dirty() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        let mut listed = tree.put("a.el", 2);
        listed.digest = Some(sha2::Sha256::digest(text("a.el", 2).as_bytes()).into());
        // written again after the listing
        tree.put("a.el", 3);
        apply(&fx, &tree, &[listed], &pass(Cause::Edit, T0 + 10)).await;
        let (files, _, _) = snapshot(&fx.s).await;
        assert!(
            files.contains(&("a.el".into(), "a.el@1".into())),
            "the old row stays: {files:?}"
        );
        let dirty = state::dirty(&fx.s).await.unwrap();
        assert_eq!(paths(&dirty), ["a.el"], "dirty for the next pass");
    })
}

/// The settle delay is a query: a save is due once quiet for the save's period; a git change holds everything until
/// `index.lock` is gone and the gitdir has been quiet for its period, and then is one pass over everything.
#[test]
fn due_waits_for_the_save_to_settle_and_git_for_its_lock() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        state::mark_dirty(&fx.s, &["a.el".into()], Cause::Edit, T0 + 1000)
            .await
            .unwrap();
        assert_eq!(
            state::due(&fx.s, T0 + 1050, &SETTLE, false).await.unwrap(),
            None
        );
        assert_eq!(
            state::due(&fx.s, T0 + 1100, &SETTLE, false).await.unwrap(),
            Some(Due::Files(vec!["a.el".into()]))
        );
        state::mark_due(&fx.s, Cause::Git, T0 + 2000).await.unwrap();
        assert_eq!(
            state::due(&fx.s, T0 + 2500, &SETTLE, false).await.unwrap(),
            None
        );
        assert_eq!(
            state::due(&fx.s, T0 + 4000, &SETTLE, true).await.unwrap(),
            None
        );
        assert_eq!(
            state::due(&fx.s, T0 + 4000, &SETTLE, false).await.unwrap(),
            Some(Due::All(Cause::Git))
        );
        assert_eq!(
            state::index_state(&fx.s).await.unwrap(),
            IndexState::Due {
                cause: Cause::Git,
                at: T0 + 2000,
                seq: 2,
            }
        );
    })
}

/// F6. A key a source refused alone is skipped: it is not missing (not offered again, not counted behind), for its
/// fingerprint only, and a text over the model's tokens never comes back.
#[test]
fn f6_a_skipped_key_is_not_missing() {
    saman::block_on_current(async {
        let fx = store().await;
        let tree = Tree::new();
        apply(
            &fx,
            &tree,
            &[tree.put("a.el", 1)],
            &pass(Cause::Startup, T0),
        )
        .await;
        let keys: Vec<[u8; 32]> = missing(&fx.s, &fx.c, 1000)
            .await
            .unwrap()
            .into_iter()
            .filter(|(k, _, _)| *k == KeyKind::Chunk)
            .map(|(_, k, _)| k)
            .collect();
        assert!(!keys.is_empty());
        let now = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        for k in &keys {
            state::skip_key(&fx.s, FP, KeyKind::Chunk, *k, SkipReason::TooLong, now)
                .await
                .unwrap();
        }
        let left: Vec<[u8; 32]> = missing(&fx.s, &fx.c, 1000)
            .await
            .unwrap()
            .into_iter()
            .filter(|(k, _, _)| *k == KeyKind::Chunk)
            .map(|(_, k, _)| k)
            .collect();
        assert!(
            left.is_empty(),
            "skipped keys are not missing: {}",
            left.len()
        );
        let l = lag(&fx.s, Some(&fx.c), hrafn::View::Base).await.unwrap();
        assert_eq!(l.chunks_behind, 0, "nor behind");
        let other = missing(&fx.s, &fx.c2, 1000).await.unwrap();
        assert!(
            other.iter().any(|(k, _, _)| *k == KeyKind::Chunk),
            "another fingerprint still lacks them"
        );
        let skipped = state::skipped(&fx.s, FP).await.unwrap();
        assert_eq!(skipped.len(), keys.len());
        assert!(
            skipped
                .iter()
                .all(|s| s.reason == SkipReason::TooLong && s.next_try.is_none())
        );
    })
}

/// One event of the property below.
#[derive(Clone, Debug)]
enum Ev {
    /// A save of file N (its version moves).
    Edit(u8),
    /// A git change.
    Git,
    /// A pass over the listing as it is, which the tree can fail to list.
    Pass(bool),
    /// The hub restarts: the store is closed and opened again.
    Restart,
}

fn ev() -> impl proptest::strategy::Strategy<Value = Ev> {
    use proptest::prelude::*;
    prop_oneof![
        (0u8..4).prop_map(Ev::Edit),
        Just(Ev::Git),
        any::<bool>().prop_map(Ev::Pass),
        Just(Ev::Restart),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Tier 1 under random events, restarts included (AGENTS.md "State"): every state the store holds reads back, a
    /// failed one has its typed reason, a restart changes nothing, and the pass that follows the last event ends it all:
    /// the dirty set is empty and the state is idle.
    #[test]
    fn tier1_property(events in proptest::collection::vec(ev(), 1..24)) {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_all_async(dir.path().join("code"))
                .await
                .unwrap();
            let db = dir.path().join("code/a.db");
            let mut s = crate::open_store_on(&db).await.unwrap();
            let tree = Tree::new();
            let mut version = [1u32; 4];
            let mut now = T0;
            let listing = |version: &[u32; 4]| -> Vec<Listed> {
                (0..4).map(|i| tree.put(&format!("f{i}.el"), version[i])).collect()
            };
            let cache = crate::open_writer_on(&dir.path().join("vectors"), FP, "{}").await.unwrap();
            for e in events {
                now += 1000;
                match e {
                    Ev::Edit(i) => {
                        version[usize::from(i)] += 1;
                        let p = format!("f{i}.el");
                        tree.put(&p, version[usize::from(i)]);
                        state::mark_dirty(&s, &[p], Cause::Edit, now).await.unwrap();
                    }
                    Ev::Git => state::mark_due(&s, Cause::Git, now).await.unwrap(),
                    Ev::Pass(lists) => {
                        let l = if lists {
                            Ok(listing(&version))
                        } else {
                            Err(io::Error::other("no listing"))
                        };
                        let p = listed_now(&s, &pass(Cause::Edit, now)).await;
                        let done = state::apply(&s, l, &tree.reader(), &[&cache], &p).await;
                        assert_eq!(done.is_ok(), lists, "a pass fails exactly when its listing does");
                    }
                    Ev::Restart => {
                        let (rows, st) = (
                            state::dirty(&s).await.unwrap(),
                            state::index_state(&s).await.unwrap(),
                        );
                        // on a runtime thread a drop cannot wait for the store thread: the open below would meet its close
                        saman::spawn_blocking("hrafn-test", move |_b| s.shutdown())
                            .await
                            .unwrap();
                        s = crate::open_store_on(&db).await.unwrap();
                        assert_eq!(state::dirty(&s).await.unwrap(), rows, "a restart keeps the dirty rows");
                        assert_eq!(state::index_state(&s).await.unwrap(), st, "a restart keeps the state");
                    }
                }
                if let IndexState::Failed { failure, retry_at } = state::index_state(&s).await.unwrap() {
                    assert!(!failure.detail.is_empty(), "a failure has its reason");
                    assert!(failure.count > 0, "a failure is counted");
                    let wait = i64::try_from(state::retry_after(failure.count).as_millis()).unwrap();
                    assert!(retry_at <= now + wait, "the wait has its bound: {retry_at}");
                }
            }
            now += 1000;
            let p = listed_now(&s, &pass(Cause::Edit, now)).await;
            state::apply(&s, Ok(listing(&version)), &tree.reader(), &[&cache], &p)
                .await
                .unwrap();
            assert!(state::dirty(&s).await.unwrap().is_empty(), "the last pass serves every dirty row");
            assert_eq!(state::index_state(&s).await.unwrap(), IndexState::Idle);
        });
    }
}
