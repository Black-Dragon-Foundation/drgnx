//! The index's plan and posting sets (speed design §2.1, §2.2, §2.3): grams read in ascending count, the common ones
//! dropped, reading stopped early, posting sets as sorted `u32` arrays, and candidates that are ids, not names.
//!
//! test-pattern: pure (D) for the plan and the sets; a real repository in a temp dir for the store's counts and reads.

use crate::exact::Repo;
use hrafn::View;
use hrafn::exact::{ExactQuery, need};
use hrafn::ngram::plan::{DROP_SHARE, GALLOP, STOP_AT, keep_reading, order};
use hrafn::ngram::sets::{intersect, union};
use hrafn::snapshot::PlanRead;
use proptest::prelude::*;
use std::collections::BTreeSet;

fn q(pattern: &str) -> ExactQuery {
    ExactQuery {
        pattern: pattern.into(),
        ..ExactQuery::default()
    }
}

/// A repository of 40 files, its index in one segment: one of them holds the rare word, thirty hold the common words,
/// ten hold neither.
async fn corpus(b2: &saman::Blocking) -> Repo {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..30 {
        files.push((
            format!("c/common{i}.txt"),
            format!("shared everyday words in file {i}\n").into_bytes(),
        ));
    }
    for i in 0..9 {
        files.push((
            format!("o/other{i}.txt"),
            format!("nothing alike {i} here\n").into_bytes(),
        ));
    }
    files.push((
        "r/rare.txt".to_string(),
        b"the zanzibar tapestry and everyday words\n".to_vec(),
    ));
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let r = Repo::new(b2, &refs).await;
    crate::settle(&r.store).await;
    r
}

/// Each gram a plan read: the blobs holding it, and the blobs there are.
async fn counts_of(store: &hrafn::CodeStore, reads: Vec<PlanRead>) -> Vec<(i64, i64)> {
    let grams: Vec<u32> = reads
        .iter()
        .filter_map(|p| match p {
            PlanRead::Gram(g) => Some(*g),
            PlanRead::Wild => None,
        })
        .collect();
    store
        .handle()
        .read(move |c| {
            let total: i64 = c.query_row("select count(*) from ngram_blob", [], |r| r.get(0))?;
            let mut out = Vec::new();
            for g in grams {
                let n: i64 = c.query_row(
                    "select coalesce(sum(n), 0) from ngram_post where gram = ?1",
                    [i64::from(g)],
                    |r| r.get(0),
                )?;
                out.push((n, total));
            }
            Ok(out)
        })
        .await
        .unwrap()
}

/// The grams are read in ascending count, and one held by more than the drop share is not read at all.
#[test]
fn the_plan_orders_grams_by_count_and_drops_the_common_ones() {
    assert_eq!(DROP_SHARE, 50);
    // 900 and 501 of 1,000 are over half; 500 is not
    let counts = [(1, 900), (2, 10), (3, 400), (4, 501), (5, 500), (6, 10)];
    assert_eq!(order(&counts, 1000), [2, 6, 3, 5]);
    // all common: nothing to read (the answer is a scan)
    assert!(order(&[(1, 600), (2, 700)], 1000).is_empty());
    assert!(order(&[], 1000).is_empty());
}

/// Reading stops once the running set is at most [`STOP_AT`] blobs, or when the next list is more than [`GALLOP`] times
/// the running set; otherwise it goes on.
#[test]
fn reading_stops_at_64_blobs_or_at_32_times() {
    assert_eq!((STOP_AT, GALLOP), (64, 32));
    assert!(keep_reading(65, 100));
    assert!(!keep_reading(64, 1), "at most 64: enough");
    assert!(!keep_reading(1, 1));
    assert!(keep_reading(1000, 32_000), "exactly 32 times is read");
    assert!(!keep_reading(1000, 32_001), "over 32 times is not");
}

fn sorted() -> impl Strategy<Value = Vec<u32>> {
    prop::collection::btree_set(0u32..4000, 0..400).prop_map(|s| s.into_iter().collect())
}

proptest! {
    /// Merge and gallop give the sets' own intersection and union, whatever the sizes (the skewed pairs gallop).
    #[test]
    fn posting_sets_intersect_and_unite_as_sets_do(
        a in sorted(),
        b in sorted(),
        big in prop::collection::btree_set(0u32..4000, 1500..3000)
            .prop_map(|s| s.into_iter().collect::<Vec<u32>>()),
        small in prop::collection::btree_set(0u32..4000, 0..20)
            .prop_map(|s| s.into_iter().collect::<Vec<u32>>()),
    ) {
        for (x, y) in [(&a, &b), (&big, &small), (&small, &big)] {
            let (sx, sy): (BTreeSet<u32>, BTreeSet<u32>) =
                (x.iter().copied().collect(), y.iter().copied().collect());
            prop_assert_eq!(intersect(x, y), sx.intersection(&sy).copied().collect::<Vec<_>>());
            prop_assert_eq!(union(x, y), sx.union(&sy).copied().collect::<Vec<_>>());
        }
    }
}

/// Each posting row carries its count (`n`, what the plan reads without decoding), the store keeps the total of
/// indexed blobs as a meta row, and `wild` is a gram, not a column.
#[test]
fn a_posting_row_carries_its_count_and_the_store_its_total() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let r = corpus(b2).await;
            let (columns, total, rows, blobs) = r
                .store
                .handle()
                .read(|c| {
                    let columns: Vec<String> = c
                        .prepare("select name from pragma_table_info('ngram_post')")?
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    let blob_columns: Vec<String> = c
                        .prepare("select name from pragma_table_info('ngram_blob')")?
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    let total: Option<String> = urdr::meta(c, "ngram_total")?;
                    let rows: Vec<(Vec<u8>, i64)> = c
                        .prepare("select ids, n from ngram_post")?
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?;
                    let blobs: i64 =
                        c.query_row("select count(*) from ngram_blob", [], |r| r.get(0))?;
                    Ok(((columns, blob_columns), total, rows, blobs))
                })
                .await
                .unwrap();
            assert!(columns.0.iter().any(|c| c == "n"), "{:?}", columns.0);
            assert!(
                !columns.1.iter().any(|c| c == "wild"),
                "wild is a posting list: {:?}",
                columns.1
            );
            assert_eq!(total, Some(blobs.to_string()), "the writer keeps the total");
            assert!(!rows.is_empty());
            for (ids, n) in rows {
                // a varint ends at the byte whose high bit is clear: one per id
                let ids_in = ids.iter().filter(|b| **b < 0x80).count() as i64;
                assert_eq!(n, ids_in, "a row's `n` is the ids it holds");
            }
        });
    })
    .unwrap();
}

/// A folded need reads the `wild` posting list (not a table), and the blob that holds the Kelvin sign is a candidate.
#[test]
fn a_folded_need_reads_the_wild_list() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(
                b,
                &[
                    ("w/kelvin.txt", "the \u{212A}elvin sign\n".as_bytes()),
                    ("a/one.txt", b"nothing special here\n"),
                    ("a/two.txt", b"nothing else either\n"),
                    ("a/three.txt", b"a third plain file\n"),
                    ("a/four.txt", b"a fourth plain file\n"),
                    ("a/five.txt", b"a fifth plain file\n"),
                    ("a/six.txt", b"a sixth plain file\n"),
                    ("a/seven.txt", b"a seventh plain file\n"),
                    ("a/eight.txt", b"an eighth plain file\n"),
                    ("a/nine.txt", b"a ninth plain file\n"),
                    ("a/ten.txt", b"a tenth plain file\n"),
                ],
            )
            .await;
            crate::settle(&r.store).await;
            let n = r
                .store
                .snapshot_planned(View::Base, need(&q("kelvin")))
                .await
                .unwrap();
            assert!(n.reads.contains(&PlanRead::Wild), "{:?}", n.reads);
            let narrow = n.narrow.expect("a rare folded literal narrows");
            let kelvin = n.snap.get("w/kelvin.txt").unwrap();
            assert!(narrow.admits(kelvin), "the wild blob is a candidate");
            let one = n.snap.get("a/one.txt").unwrap();
            assert!(
                !narrow.admits(one),
                "a plain blob that lacks the grams is not"
            );
        });
    })
    .unwrap();
}

/// The plan names its reads: the grams in ascending count, none held by more than half of the blobs; a common gram is
/// never read, and a need of only common grams is a scan.
#[test]
fn the_plan_reads_the_rare_grams_first_and_never_a_common_one() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = corpus(b).await;
            let counts = |reads: Vec<PlanRead>| counts_of(&r.store, reads);
            let rare = r
                .store
                .snapshot_planned(View::Base, need(&q("zanzibar tapestry")))
                .await
                .unwrap();
            assert!(rare.narrow.is_some(), "a literal one file holds narrows");
            let read = counts(rare.reads).await;
            assert!(!read.is_empty(), "the plan read lists");
            assert!(
                read.windows(2).all(|w| w[0].0 <= w[1].0),
                "ascending by count: {read:?}"
            );
            assert!(
                read.iter().all(|(n, total)| n * 100 <= total * 50),
                "none over half of the blobs: {read:?}"
            );
            // thirty of forty files hold these words: every gram of the literal is common
            let common = r
                .store
                .snapshot_planned(View::Base, need(&q("shared everyday words")))
                .await
                .unwrap();
            assert!(common.narrow.is_none(), "a common literal is a scan");
            assert!(
                common.reads.is_empty(),
                "no common gram is read: {:?}",
                common.reads
            );
        });
    })
    .unwrap();
}

/// Candidates are ids the snapshot maps, not names: every indexed file's entry carries the id of its blob, and the
/// scan with them answers what the scan without them answers.
#[test]
fn candidates_are_ids_and_the_answer_is_the_same() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = corpus(b).await;
            let n = r
                .store
                .snapshot_planned(View::Base, need(&q("zanzibar")))
                .await
                .unwrap();
            assert!(
                n.snap.files().all(|(_, e)| e.nid.is_some()),
                "every blob is indexed"
            );
            let narrow = n.narrow.as_ref().expect("narrows");
            assert_eq!(narrow.len(), 1);
            let with = crate::scan_on(&n.snap, &r.root, |_, _| true, &q("zanzibar"), Some(narrow))
                .await
                .unwrap();
            assert_eq!(with.hits.len(), 1);
            assert_eq!(with, r.scan(&q("zanzibar")).await);
        });
    })
    .unwrap();
}
