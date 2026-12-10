//! The published snapshot and the read pool (speed design §2.3, §2.5, §5 tasks 4 and 5): a query is answered while
//! the store thread is held by a long write; its index read and its snapshot are of one epoch; a save writes the next
//! snapshot through, with no read of the rows; and a fold keeps the saves that land while it runs.
//!
//! test-pattern: handshake (the held writer and the read's seam are released by the test, step by step).

use crate::exact::Repo;
use crate::saves::{blob_of, both, put_async, q, save};
use hrafn::View;
use hrafn::exact::need;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("a/one.txt", b"first file about haystack\n"),
        ("a/two.txt", b"second file about needles\n"),
        ("a/three.txt", b"third file with words\n"),
        ("a/four.txt", b"fourth file with words\n"),
        ("a/five.txt", b"fifth file with words\n"),
        ("a/six.txt", b"sixth file with words\n"),
        ("c/needle.md", b"a needle in a haystack\n"),
        ("c/other.md", b"nothing to see here\n"),
    ]
}

/// A planned read is answered while the store thread runs a long write: it needs the thread for nothing.
#[test]
fn a_query_is_answered_while_the_writer_is_held() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let r = Arc::new(Repo::new(b2, &files()).await);
            let (held_tx, held_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let holder = Arc::clone(&r);
            let hold = saman::spawn("pool-test-hold", async move {
                holder
                    .store
                    .handle()
                    .read(move |_| {
                        held_tx.send(()).unwrap();
                        // the store thread is no runtime's: it takes its own token
                        saman::entry(|b| saman::recv(b, &release_rx).unwrap())
                            .expect("the store thread takes the token");
                        Ok(())
                    })
                    .await
            });
            saman::spawn_blocking("pool-test", move |b| saman::recv(b, &held_rx).unwrap())
                .await
                .unwrap();
            let done = Arc::new(AtomicBool::new(false));
            let (flag, asker) = (Arc::clone(&done), Arc::clone(&r));
            let ask = saman::spawn("pool-test-ask", async move {
                let n = asker
                    .store
                    .snapshot_planned(View::Base, need(&q("needle")))
                    .await
                    .unwrap();
                flag.store(true, Ordering::SeqCst);
                n
            });
            let waited = Arc::clone(&done);
            let answered = saman::spawn_blocking("pool-test", move |_b| {
                skuld::wait_until("a query answered while the writer is held", 10, || {
                    waited.load(Ordering::SeqCst).then_some(())
                })
            });
            let outcome = answered.await;
            release_tx.send(()).unwrap();
            hold.await.unwrap().unwrap();
            outcome.unwrap();
            let n = ask.await.unwrap();
            let with = crate::scan_on(
                &n.snap,
                &r.root,
                |_, _| true,
                &q("needle"),
                n.narrow.as_ref(),
            )
            .await
            .unwrap();
            assert_eq!(
                with,
                crate::scan_on(&n.snap, &r.root, |_, _| true, &q("needle"), None)
                    .await
                    .unwrap()
            );
            assert!(!with.hits.is_empty());
        });
    })
    .unwrap();
}

/// A read begun before a commit is answered at that epoch: its snapshot is the epoch's, so its candidates (from an
/// index of that epoch) and the snapshot agree, and a file the commit added is simply not in the answer.
#[test]
fn a_read_pairs_the_index_and_the_snapshot_of_one_epoch() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let r = Arc::new(Repo::new(b2, &files()).await);
            let e0 = r.store.epoch().await.unwrap();
            let (ready_tx, ready_rx) = mpsc::channel::<()>();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let go_rx = Mutex::new(go_rx);
            let once = AtomicBool::new(false);
            r.store.on_read_begin(move || {
                if !once.swap(true, Ordering::SeqCst) {
                    annall::done(ready_tx.send(()), "pool test: the read began");
                    // the store thread is no runtime's: it takes its own token
                    saman::entry(|b| {
                        annall::done(
                            saman::recv(b, &saman::lock(&go_rx)),
                            "pool test: the commit landed",
                        )
                    })
                    .expect("the store thread takes the token");
                }
            });
            let asker = Arc::clone(&r);
            let ask = saman::spawn("pool-test-ask", async move {
                asker
                    .store
                    .snapshot_planned(View::Base, need(&q("latecomer")))
                    .await
                    .unwrap()
            });
            let ready = Mutex::new(ready_rx);
            saman::spawn_blocking("pool-test", move |_b| {
                skuld::wait_until("the read began", 10, || saman::lock(&ready).try_recv().ok())
            })
            .await
            .unwrap();
            // the commit lands between the read's transaction and its look for the snapshot
            put_async(&r.root, "n/late.txt", b"the latecomer word\n").await;
            crate::saves::git(b2, &r.root, &["add", "n/late.txt"]);
            let s = save(&r, &[("n/late.txt", 1)]).await;
            assert_eq!(s.fast, ["n/late.txt"], "{s:?}");
            go_tx.send(()).unwrap();
            let n = ask.await.unwrap();
            assert_eq!(
                n.snap.epoch, e0,
                "the read's epoch is the one its transaction saw"
            );
            assert!(n.snap.get("n/late.txt").is_none());
            let with = crate::scan_on(
                &n.snap,
                &r.root,
                |_, _| true,
                &q("latecomer"),
                n.narrow.as_ref(),
            )
            .await
            .unwrap();
            let without = crate::scan_on(&n.snap, &r.root, |_, _| true, &q("latecomer"), None)
                .await
                .unwrap();
            assert_eq!(with, without);
            // and the next read is the new epoch's
            let after = both(&r, &q("latecomer")).await;
            assert_eq!(after.hits.len(), 1, "{after:?}");
        });
    })
    .unwrap();
}

/// A save writes the next snapshot through: the rows are not read again, and the snapshot is the new epoch's.
#[test]
fn a_save_publishes_the_next_snapshot_without_reading_the_rows() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let reads = r.store.snapshot_reads();
            assert!(
                reads >= 1,
                "the snapshot was read once, at open or at the first look"
            );
            r.snap().await;
            put_async(&r.root, "a/one.txt", b"changed one\n").await;
            put_async(&r.root, "a/two.txt", b"changed two\n").await;
            save(&r, &[("a/one.txt", 1), ("a/two.txt", 2)]).await;
            let snap = r.snap().await;
            both(&r, &q("changed")).await;
            assert_eq!(r.store.snapshot_reads(), reads, "no read of the rows");
            assert_eq!(snap.epoch, r.store.epoch().await.unwrap());
            for p in ["a/one.txt", "a/two.txt"] {
                let e = snap.get(p).unwrap();
                assert_eq!(e.blob, blob_of(b, &r.root, p));
                assert!(e.nid.is_some(), "the save indexed its blob: {e:?}");
            }
        });
    })
    .unwrap();
}

/// A fold computed while saves land swaps in without losing them, and moves no epoch.
#[test]
fn a_fold_keeps_the_saves_that_land_while_it_runs() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            r.store.set_fold_min(2);
            let paths = [
                "a/one.txt",
                "a/two.txt",
                "a/three.txt",
                "a/four.txt",
                "a/five.txt",
            ];
            // the first pass's rows are the delta of the empty store: fold them into the base
            let first = r
                .store
                .fold_begin(View::Base)
                .await
                .unwrap()
                .expect("the pass's rows are over the threshold");
            r.store.fold_swap(first).await.unwrap();
            assert_eq!(r.snap().await.delta_len(), 0);
            assert!(
                r.store.fold_begin(View::Base).await.unwrap().is_none(),
                "no delta, no fold"
            );
            for (i, p) in paths[..3].iter().enumerate() {
                put_async(&r.root, p, format!("before the fold {i}\n").as_bytes()).await;
                save(&r, &[(p, i as u64 + 1)]).await;
            }
            assert_eq!(r.snap().await.delta_len(), 3);
            let fold = r
                .store
                .fold_begin(View::Base)
                .await
                .unwrap()
                .expect("3 paths are over the threshold");
            for (i, p) in paths[3..].iter().enumerate() {
                put_async(&r.root, p, format!("while it runs {i}\n").as_bytes()).await;
                save(&r, &[(p, i as u64 + 10)]).await;
            }
            let before = r.store.epoch().await.unwrap();
            r.store.fold_swap(fold).await.unwrap();
            assert_eq!(
                r.store.epoch().await.unwrap(),
                before,
                "a fold moves no epoch"
            );
            let snap = r.snap().await;
            assert_eq!(snap.epoch, before);
            assert_eq!(
                snap.delta_len(),
                2,
                "what landed after the fold's epoch stays in the delta"
            );
            for p in paths {
                assert_eq!(snap.get(p).unwrap().blob, blob_of(b, &r.root, p), "{p}");
            }
            let found = both(&r, &q("while it runs")).await;
            assert_eq!(found.hits.len(), 2, "{found:?}");
        });
    })
    .unwrap();
}
