//! The streamed scan and the verification of bytes by status (speed design §2.4, §5 tasks 6 and 7): a first hit reads
//! only the files it needs; a row whose file's status is the row's is trusted without a hash, a racy one is hashed, and
//! a restamp makes it clean once the window has passed.
//!
//! test-pattern: pure (D): files are written and backdated by the test; the clock the restamp reads is an argument.

use crate::exact::Repo;
use crate::saves::{put_async, q};
use hrafn::exact::{ExactQuery, RUN};
use hrafn::save::restamp;
use hrafn::state::Cause;
use std::path::Path;
use std::time::Duration;

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("a/one.txt", b"first file about haystack\n"),
        ("a/two.txt", b"second file about needles\n"),
        ("c/needle.md", b"a needle in a haystack\n"),
        ("c/other.md", b"nothing to see here\n"),
    ]
}

/// REL's modification time set to that long ago.
async fn backdate(root: &Path, rel: &str, ago: Duration) {
    let f = eitri::open_existing_async(&root.join(rel)).await.unwrap();
    f.set_modified(stund::wall() - ago).unwrap();
}

fn now_ns(plus: Duration) -> i128 {
    (stund::wall() + plus)
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i128
}

/// A scan that stops at the limit reads the matching files up to it and what the workers had in flight, not the tree.
#[test]
fn a_streamed_first_hit_reads_only_the_files_it_needs() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let owned: Vec<(String, Vec<u8>)> = (0..400)
                .map(|i| {
                    (
                        format!("s/f{i:03}.txt"),
                        format!("a matching line {i}\n").into_bytes(),
                    )
                })
                .collect();
            let refs: Vec<(&str, &[u8])> = owned
                .iter()
                .map(|(p, b)| (p.as_str(), b.as_slice()))
                .collect();
            let r = Repo::new(b2, &refs).await;
            let first = ExactQuery {
                limit: 1,
                ..q("matching")
            };
            let a = r.scan(&first).await;
            assert_eq!(a.hits.len(), 1);
            assert!(!a.complete);
            let workers = std::thread::available_parallelism().map_or(1, usize::from);
            assert!(
                a.cost.files_read >= 2,
                "the limit's two hits were read: {}",
                a.cost.files_read
            );
            assert!(
                a.cost.files_read <= 2 + workers * RUN,
                "{} files read (limit + 1 and a run per worker, {workers} workers of {RUN})",
                a.cost.files_read
            );
            // a complete answer reads every one
            let all = r.scan(&q("matching")).await;
            assert_eq!(all.cost.files_read, 400);
        });
    })
    .unwrap();
}

/// A row whose file's status is the row's is trusted: no hash. A racy row is hashed, and a restamp after the window
/// makes it clean. A file changed under the row is found by the status and the hash, and searched in its newer bytes (`newer`).
#[test]
fn a_clean_row_is_not_hashed_and_a_racy_one_is_until_it_is_restamped() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            // the rows were written moments after their files: racy. Their files now look an hour old
            for (p, _) in files() {
                backdate(&r.root, p, Duration::from_secs(3600)).await;
            }
            let racy = r.scan(&q("needle")).await;
            assert!(racy.cost.files_read > 0);
            assert_eq!(
                racy.cost.hashed, racy.cost.files_read,
                "a racy row's bytes are hashed"
            );
            let stamped = restamp(&r.store, &r.root, now_ns(Duration::from_secs(10)))
                .await
                .unwrap();
            assert_eq!(stamped, 4, "the four racy rows");
            let clean = r.scan(&q("needle")).await;
            assert!(clean.cost.files_read > 0);
            assert_eq!(clean.cost.hashed, 0, "the status vouches for the bytes");
            assert_eq!(clean, racy, "the same answer, hashed or not");
            // the same size and the same mtime, rewritten in place: the change time moved, so the bytes are hashed, and
            // they are not the row's
            let before = eitri::fs::metadata_async(r.root.join("c/needle.md"))
                .await
                .unwrap()
                .modified()
                .unwrap();
            eitri::write_in_place_async(&r.root.join("c/needle.md"), b"a noodle in a haystack\n")
                .await
                .unwrap();
            let f = eitri::open_existing_async(&r.root.join("c/needle.md"))
                .await
                .unwrap();
            f.set_modified(before).unwrap();
            let changed = r.scan(&q("noodle")).await;
            assert_eq!(changed.newer, ["c/needle.md"], "{changed:?}");
            assert!(changed.moved.is_empty(), "{changed:?}");
            let paths: Vec<&str> = changed.hits.iter().map(|h| h.path.as_str()).collect();
            assert_eq!(paths, ["c/needle.md"], "the newer bytes are searched");
        });
    })
    .unwrap();
}

/// A restamp that finds a file whose bytes are no longer the row's stamps nothing for it and marks it dirty.
#[test]
fn a_restamp_marks_a_changed_file_dirty_and_stamps_nothing_for_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            put_async(&r.root, "c/other.md", b"quietly changed\n").await;
            let stamped = restamp(&r.store, &r.root, now_ns(Duration::from_secs(10)))
                .await
                .unwrap();
            assert_eq!(stamped, 3, "the other three rows");
            let dirty = hrafn::state::dirty(&r.store).await.unwrap();
            assert!(
                dirty
                    .iter()
                    .any(|d| d.path == "c/other.md" && d.cause == Cause::Edit),
                "{dirty:?}"
            );
        });
    })
    .unwrap();
}
