//! The index's merges (speed design §2.7, §5 task 9): size-tiered, begun and written in chunks of one small
//! transaction each, swapped in by one more, never moving the epoch; a query and a save made in between are answered;
//! a blob that comes back while a merge ran is not lost; a `building` segment a kill left is gone at open.
//!
//! test-pattern: pure (D): the merge is driven one step at a time by the test.

use crate::exact::Repo;
use crate::saves::{both, git, put_async, q, save};
use hrafn::CodeStore;
use hrafn::ngram::merge::{MergeStep, SegState, step};

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("a/one.txt", b"first file about haystack\n"),
        ("a/two.txt", b"second file about needles\n"),
    ]
}

/// Nine more passes, a file each: with the first, ten level-0 segments (a pass no longer merges). A pass of one file
/// leaves it fresh, so each is settled into its segment.
async fn nine_passes(b: &saman::Blocking, r: &Repo) {
    crate::settle(&r.store).await;
    for i in 0..9 {
        put_async(
            &r.root,
            &format!("m/g{i}.txt"),
            format!("merge file {i} unique{i} with a few more words to make grams\n").as_bytes(),
        )
        .await;
        git(b, &r.root, &["add", "-A", "-f"]);
        git(b, &r.root, &["commit", "-q", "-m", "more"]);
        r.index(b).await;
        crate::settle(&r.store).await;
    }
}

async fn live(r: &Repo) -> usize {
    r.store
        .ngram_segments()
        .await
        .unwrap()
        .iter()
        .filter(|s| s.state == SegState::Live)
        .count()
}

/// Steps until the merge has begun and written one chunk.
async fn begun(r: &Repo) {
    r.store.set_merge_chunk(16);
    assert_eq!(
        step(&r.store).await.unwrap(),
        MergeStep::Began,
        "a level of ten segments is due"
    );
    assert_eq!(step(&r.store).await.unwrap(), MergeStep::Chunk);
}

/// Steps to the end of the job (its swap, or its refusal), and on to idle; every step is returned.
async fn to_idle(store: &CodeStore) -> Vec<MergeStep> {
    let mut out = Vec::new();
    for _ in 0..500 {
        let s = step(store).await.unwrap();
        out.push(s);
        if s == MergeStep::Idle {
            return out;
        }
    }
    panic!("the merge does not end: {out:?}");
}

/// A pass writes its segment and merges nothing; the steps merge them by size tier, in chunks, and the answers stay.
#[test]
fn segments_merge_in_steps_and_the_answers_stay() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            nine_passes(b, &r).await;
            let before = live(&r).await;
            assert!(
                before >= 9,
                "{before} segments after ten passes: a pass merges nothing"
            );
            let epoch = r.store.epoch().await.unwrap();
            r.store.set_merge_chunk(16);
            let steps = to_idle(&r.store).await;
            assert!(steps.contains(&MergeStep::Began), "{steps:?}");
            assert!(
                steps.iter().filter(|s| **s == MergeStep::Chunk).count() >= 2,
                "a merge is written in chunks: {steps:?}"
            );
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert!(live(&r).await < before);
            assert_eq!(
                r.store.epoch().await.unwrap(),
                epoch,
                "a merge moves no epoch"
            );
            let segs = r.store.ngram_segments().await.unwrap();
            assert!(
                segs.iter().all(|s| s.state != SegState::Building),
                "{segs:?}"
            );
            for i in [0, 4, 8] {
                let a = both(&r, &q(&format!("unique{i}"))).await;
                assert_eq!(a.hits.len(), 1, "unique{i}: {a:?}");
            }
        });
    })
    .unwrap();
}

/// A query and a save made while a merge is half written are answered, and equal the answers without the index.
#[test]
fn a_query_and_a_save_during_a_chunked_merge_are_answered() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            nine_passes(b, &r).await;
            begun(&r).await;
            assert_eq!(both(&r, &q("unique4")).await.hits.len(), 1);
            put_async(&r.root, "m/g4.txt", b"merge file 4 changed4 words\n").await;
            let s = save(&r, &[("m/g4.txt", 1)]).await;
            assert_eq!(s.fast, ["m/g4.txt"], "{s:?}");
            assert_eq!(both(&r, &q("changed4")).await.hits.len(), 1);
            assert!(both(&r, &q("unique4")).await.hits.is_empty());
            let steps = to_idle(&r.store).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert_eq!(both(&r, &q("changed4")).await.hits.len(), 1);
            assert_eq!(both(&r, &q("unique3")).await.hits.len(), 1);
        });
    })
    .unwrap();
}

/// A blob the merge had filtered out as dead comes back (a revert) before the swap: the merge deleted the dead blob's
/// row with the ids it dropped, so the revert is indexed afresh under a new id, and the file is still found.
#[test]
fn a_revert_during_a_chunked_merge_is_found_after_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            nine_passes(b, &r).await;
            let original = eitri::fs::read_async(r.root.join("m/g0.txt"))
                .await
                .unwrap();
            put_async(&r.root, "m/g0.txt", b"merge file 0 changedzero\n").await;
            assert_eq!(save(&r, &[("m/g0.txt", 1)]).await.fast, ["m/g0.txt"]);
            begun(&r).await;
            put_async(&r.root, "m/g0.txt", &original).await;
            assert_eq!(save(&r, &[("m/g0.txt", 2)]).await.fast, ["m/g0.txt"]);
            let steps = to_idle(&r.store).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            let a = both(&r, &q("unique0")).await;
            assert_eq!(a.hits.len(), 1, "{a:?}");
            assert!(a.moved.is_empty(), "{a:?}");
        });
    })
    .unwrap();
}

/// A `building` segment a kill left is deleted at open: it was never live.
#[test]
fn a_building_segment_at_a_kill_is_gone_at_open() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let mut r = Repo::new(b, &files()).await;
            nine_passes(b, &r).await;
            begun(&r).await;
            let before = r.store.ngram_segments().await.unwrap();
            assert!(
                before.iter().any(|s| s.state == SegState::Building),
                "{before:?}"
            );
            crate::restart_store(&mut r.store).await;
            let after = r.store.ngram_segments().await.unwrap();
            assert!(
                after.iter().all(|s| s.state != SegState::Building),
                "{after:?}"
            );
            assert_eq!(both(&r, &q("unique5")).await.hits.len(), 1);
            to_idle(&r.store).await;
            assert_eq!(both(&r, &q("unique5")).await.hits.len(), 1);
        });
    })
    .unwrap();
}

/// How many posting rows the segments of STATE have.
async fn rows_of(r: &Repo, state: &'static str) -> i64 {
    r.store
        .handle()
        .read(move |c| {
            Ok(c.query_row(
                "select count(*) from ngram_post p join ngram_seg s on s.id = p.seg where s.state = ?1",
                [state],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// A saved file whose text changes and comes back while the fresh rows move into their segment is still found.
#[test]
fn a_text_that_comes_back_while_it_moves_is_found() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            for i in 0..70u64 {
                let name = format!("s/s{i}.txt");
                put_async(
                    &r.root,
                    &name,
                    format!("saved file {i} only{i}x\n").as_bytes(),
                )
                .await;
                git(b, &r.root, &["add", &name]);
                assert_eq!(save(&r, &[(&name, i + 1)]).await.fast, [name.as_str()]);
            }
            begun(&r).await;
            put_async(&r.root, "s/s0.txt", b"saved file 0 changedzero\n").await;
            assert_eq!(save(&r, &[("s/s0.txt", 71)]).await.fast, ["s/s0.txt"]);
            put_async(&r.root, "s/s0.txt", b"saved file 0 only0x\n").await;
            assert_eq!(save(&r, &[("s/s0.txt", 72)]).await.fast, ["s/s0.txt"]);
            let steps = to_idle(&r.store).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            let a = both(&r, &q("only0x")).await;
            assert_eq!(a.hits.len(), 1, "{a:?}");
            assert!(a.moved.is_empty(), "{a:?}");
        });
    })
    .unwrap();
}

/// The merger's work for 256 saves is fewer transactions than there were saves.
#[test]
fn the_merger_makes_fewer_transactions_than_there_were_saves() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            for i in 0..256u64 {
                let name = format!("s/s{i}.txt");
                put_async(
                    &r.root,
                    &name,
                    format!("saved file {i} only{i}x\n").as_bytes(),
                )
                .await;
                git(b, &r.root, &["add", &name]);
                assert_eq!(save(&r, &[(&name, i + 1)]).await.fast, [name.as_str()]);
            }
            let steps = to_idle(&r.store).await;
            assert!(steps.len() < 256, "{} steps: {steps:?}", steps.len());
            assert!(live(&r).await >= 2, "{steps:?}");
            assert_eq!(both(&r, &q("only200x")).await.hits.len(), 1);
        });
    })
    .unwrap();
}

/// 70 saved files are fresh rows; the merger writes them as one segment in steps, and each is found before, between the
/// steps, after a kill that cut the segment, and after the swap.
#[test]
fn fresh_blobs_become_one_segment_in_steps_and_a_kill_loses_none() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let mut r = Repo::new(b, &files()).await;
            for i in 0..70u64 {
                let name = format!("s/s{i}.txt");
                put_async(
                    &r.root,
                    &name,
                    format!("saved file {i} only{i}x\n").as_bytes(),
                )
                .await;
                git(b, &r.root, &["add", &name]);
                assert_eq!(save(&r, &[(&name, i + 1)]).await.fast, [name.as_str()]);
            }
            assert_eq!(live(&r).await, 0, "a save writes no segment");
            assert_eq!(both(&r, &q("only7x")).await.hits.len(), 1);
            begun(&r).await;
            assert_eq!(both(&r, &q("only69x")).await.hits.len(), 1);
            crate::restart_store(&mut r.store).await;
            assert_eq!(both(&r, &q("only7x")).await.hits.len(), 1);
            let steps = to_idle(&r.store).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert_eq!(live(&r).await, 1, "{steps:?}");
            for i in [0, 7, 69] {
                assert_eq!(both(&r, &q(&format!("only{i}x"))).await.hits.len(), 1);
            }
        });
    })
    .unwrap();
}

/// Each step of a merge writes a bounded part, however many different grams its inputs have together: a posting row is a
/// page of its own in the store's log, and a step that writes tens of thousands of them holds back every other writer.
#[test]
fn a_merge_step_writes_a_bounded_part() {
    /// 2 MiB of 4 KiB pages, the row that passes the limit with them.
    const MOST: i64 = 513;
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &files()).await;
            let mut seed = 7u64;
            crate::settle(&r.store).await;
            for i in 0..9 {
                let mut text = format!("unique{i}\n");
                for at in 0..4000 {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    let digit = u32::try_from((seed >> 33) % 36).unwrap();
                    text.push(char::from_digit(digit, 36).unwrap());
                    if at % 60 == 59 {
                        text.push('\n');
                    }
                }
                put_async(&r.root, &format!("m/g{i}.txt"), text.as_bytes()).await;
                git(b, &r.root, &["add", "-A", "-f"]);
                git(b, &r.root, &["commit", "-q", "-m", "more"]);
                r.index(b).await;
                crate::settle(&r.store).await;
            }
            let (mut written, mut steps) = (0, 0);
            loop {
                let before = (rows_of(&r, "building").await, rows_of(&r, "dropped").await);
                let did = step(&r.store).await.unwrap();
                if did == MergeStep::Idle {
                    break;
                }
                if did == MergeStep::Chunk {
                    let made = rows_of(&r, "building").await - before.0;
                    let swept = before.1 - rows_of(&r, "dropped").await;
                    assert!(made <= MOST, "one step wrote {made} rows");
                    assert!(swept <= MOST, "one step deleted {swept} rows");
                    written += made;
                }
                steps += 1;
                assert!(steps < 2000, "the merge does not end");
            }
            assert!(written > 10_000, "only {written} rows: the merge was small");
            for i in [0, 4, 8] {
                let a = both(&r, &q(&format!("unique{i}"))).await;
                assert_eq!(a.hits.len(), 1, "unique{i}: {a:?}");
            }
        });
    })
    .unwrap();
}
