//! The machine-wide vector cache (Hrafn redesign Tasks 11 and 13): one file per fingerprint, its one writer and its
//! readers, then its holders and its collection.
//!
//! test-pattern: pure (D): the cache's thread answers in order, and the time is a number the test gives (no clock).

use crate::open_writer_on;
use hrafn::cache::{MIN_CAP, QuantRow, VectorCache, default_cap};
use hrafn::{KeyKind, StoreError};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const REC: &str = r#"{"model_id":"test-model","dims":4}"#;
const DIMS: u32 = 4;
/// A holder's checkout counts as gone after this, with no folder at its root.
const IDLE: Duration = Duration::from_secs(14 * 24 * 3600);
/// The bytes of one stored row of DIMS: its key, one byte of sign bits and the int8 values.
const ROW: u64 = 32 + 1 + DIMS as u64;

fn fp(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn key(n: u8) -> [u8; 32] {
    let mut k = [0u8; 32];
    k[0] = n;
    k
}

fn v(x: [f32; 4]) -> Vec<f32> {
    x.to_vec()
}

/// The writer of fingerprint `a` in DIR, opened on the blocking class.
async fn writer_on(dir: &Path) -> VectorCache {
    open_writer_on(dir, &fp('a'), REC).await.unwrap()
}

/// What `put` stores for V.
fn stored(k: [u8; 32], x: [f32; 4]) -> QuantRow {
    let (bits, ints, scale) = urdr::graph::search::vec::quantize(&x);
    let mut vec = bits;
    vec.extend(ints.iter().map(|&i| i as u8));
    QuantRow {
        key: k,
        bits: 8,
        vec,
        scale,
    }
}

/// Pattern D. A cache names its model from the record it was made with, for a model no embedder states now (the status
/// shows it instead of `?`); a record with no name gives none.
#[test]
fn a_cache_names_its_model_from_its_record() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let c = writer_on(dir.path()).await;
        assert_eq!(c.model_id().await.as_deref(), Some("test-model"));
        let other = tempfile::tempdir().unwrap();
        let bare = open_writer_on(other.path(), &fp('b'), r#"{"dims":4}"#)
            .await
            .unwrap();
        assert_eq!(bare.model_id().await, None);
    })
}

/// Pattern D. A vector goes in quantized and comes back as stored, each kind apart; a vector pack's rows go in as they
/// are; a reader sees the writer's rows and cannot write; the file is `<dir>/<hex16>.db`, mode 0600.
#[test]
fn put_get_round_trip() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let c = writer_on(dir.path()).await;
        assert_eq!(c.path(), dir.path().join("aaaaaaaaaaaaaaaa.db"));
        assert_eq!(c.fp_hex(), fp('a'));
        c.put(
            KeyKind::Chunk,
            DIMS,
            &[
                (key(1), v([1.0, 0.0, 0.0, 0.0])),
                (key(2), v([0.0, -0.5, 0.5, 0.0])),
            ],
        )
        .await
        .unwrap();
        c.put(KeyKind::Path, DIMS, &[(key(1), v([0.0, 0.0, 1.0, 0.0]))])
            .await
            .unwrap();
        assert_eq!(
            c.has(KeyKind::Chunk, &[key(1), key(3), key(2)])
                .await
                .unwrap(),
            [true, false, true]
        );
        assert_eq!(c.has(KeyKind::Path, &[key(2)]).await.unwrap(), [false]);
        let got = c
            .get(KeyKind::Chunk, &[key(2), key(3), key(1)])
            .await
            .unwrap();
        assert_eq!(
            got,
            [
                stored(key(2), [0.0, -0.5, 0.5, 0.0]),
                stored(key(1), [1.0, 0.0, 0.0, 0.0])
            ]
        );
        assert_eq!(
            c.get(KeyKind::Path, &[key(1)]).await.unwrap(),
            [stored(key(1), [0.0, 0.0, 1.0, 0.0])]
        );
        let mode = eitri::fs::metadata_async(c.path())
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // rows already quantized go in as they are
        let other = tempfile::tempdir().unwrap();
        let o = crate::open_writer_on(other.path(), &fp('b'), REC)
            .await
            .unwrap();
        o.put_quantized(KeyKind::Chunk, &got).await.unwrap();
        assert_eq!(o.get(KeyKind::Chunk, &[key(2), key(1)]).await.unwrap(), got);

        // a reader sees what the writer wrote, and writes nothing
        let r = crate::open_on(dir.path(), &fp('a'), REC).await.unwrap();
        assert_eq!(r.get(KeyKind::Chunk, &[key(2), key(1)]).await.unwrap(), got);
        assert!(
            r.put(KeyKind::Chunk, DIMS, &[(key(9), v([1.0, 0.0, 0.0, 0.0]))])
                .await
                .is_err()
        );
        assert_eq!(c.has(KeyKind::Chunk, &[key(9)]).await.unwrap(), [false]);
    })
}

/// Pattern D. A row of another length than the dims given is an error naming both, and nothing of its batch is written.
#[test]
fn dims_checked() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let c = writer_on(dir.path()).await;
        let err = c
            .put(
                KeyKind::Chunk,
                DIMS,
                &[
                    (key(1), v([1.0, 0.0, 0.0, 0.0])),
                    (key(2), vec![1.0, 0.0, 0.0, 0.0, 0.5]),
                ],
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("5 dims") && msg.contains('4'), "{msg}");
        assert_eq!(
            c.has(KeyKind::Chunk, &[key(1), key(2)]).await.unwrap(),
            [false, false],
            "nothing of the batch"
        );
    })
}

/// Pattern D. A file whose `meta.fingerprint` is another fingerprint's is refused, by a writer and by a reader, and
/// nothing is written to it.
#[test]
fn wrong_fingerprint_file_is_refused() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let c = writer_on(dir.path()).await;
            c.put(KeyKind::Chunk, DIMS, &[(key(1), v([1.0, 0.0, 0.0, 0.0]))])
                .await
                .unwrap();
            let a = c.path().to_path_buf();
            c.shutdown(b2);
            // b's file name, a's file
            let b = VectorCache::file_of(dir.path(), &fp('b'));
            eitri::fs::copy_async(&a, &b).await.unwrap();
            let before = eitri::fs::read_async(&b).await.unwrap();
            for refused in [
                crate::open_writer_on(dir.path(), &fp('b'), REC).await,
                crate::open_on(dir.path(), &fp('b'), REC).await,
            ] {
                match refused {
                    Err(StoreError::Mismatch(why)) => assert!(why.contains(&fp('a')), "{why}"),
                    Err(e) => panic!("refused for another reason: {e}"),
                    Ok(_) => panic!("a file of another fingerprint was opened"),
                }
            }
            assert_eq!(
                eitri::fs::read_async(&b).await.unwrap(),
                before,
                "nothing written"
            );
            // a's own fingerprint still opens it
            let again = writer_on(dir.path()).await;
            assert_eq!(again.has(KeyKind::Chunk, &[key(1)]).await.unwrap(), [true]);
        })
    })
    .unwrap();
}

/// Pattern D. Two fingerprints with the same first 16 hex characters name the same file: the second is refused by
/// the file's `meta`, and the first's vectors stay.
#[test]
fn hex16_collision_is_refused_by_meta() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let one = format!("0123456789abcdef{}", "1".repeat(48));
            let two = format!("0123456789abcdef{}", "2".repeat(48));
            assert_eq!(
                VectorCache::file_of(dir.path(), &one),
                VectorCache::file_of(dir.path(), &two)
            );
            let c = crate::open_writer_on(dir.path(), &one, REC).await.unwrap();
            c.put(KeyKind::Chunk, DIMS, &[(key(1), v([1.0, 0.0, 0.0, 0.0]))])
                .await
                .unwrap();
            c.shutdown(b);
            assert!(matches!(
                crate::open_writer_on(dir.path(), &two, REC).await,
                Err(StoreError::Mismatch(_))
            ));
            assert!(matches!(
                crate::open_on(dir.path(), &two, REC).await,
                Err(StoreError::Mismatch(_))
            ));
            let c = crate::open_writer_on(dir.path(), &one, REC).await.unwrap();
            assert_eq!(c.has(KeyKind::Chunk, &[key(1)]).await.unwrap(), [true]);
        })
    })
    .unwrap();
}

/// Pattern D (Review Focus 4). While a writer in another process holds the cache's lease (urdr's `<db>.writer`; here a
/// lock that no lease of this process holds), a second writer is refused, saying who holds it; a reader is never
/// blocked and sees the writer's commits; once the lock is gone, another may write. (A writer of this process is waited
/// for: `urdr`'s lease tests.)
#[test]
fn second_writer_is_refused_readers_continue() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let w = writer_on(dir.path()).await;
            w.put(KeyKind::Chunk, DIMS, &[(key(1), v([1.0, 0.0, 0.0, 0.0]))])
                .await
                .unwrap();
            let mut lock = w.path().as_os_str().to_owned();
            lock.push(".writer");
            w.shutdown(b);
            let mut elsewhere = eitri::open_lock(b, std::path::Path::new(&lock), 0o600).unwrap();
            elsewhere.try_lock().unwrap();
            // the other process's PID, as its lease writes it into the lock file
            std::io::Write::write_all(&mut *elsewhere, b"4194305").unwrap();
            match crate::open_writer_on(dir.path(), &fp('a'), REC).await {
                Err(e @ StoreError::Busy { .. }) => {
                    let why = e.to_string();
                    assert!(why.contains("the cache is written by hub"), "{why}");
                    // the lock file names the writer that holds the lease
                    assert!(why.contains("4194305"), "{why}");
                }
                Err(e) => panic!("refused for another reason: {e}"),
                Ok(_) => panic!("a second writer was let in"),
            }
            let r = crate::open_on(dir.path(), &fp('a'), REC).await.unwrap();
            assert_eq!(r.has(KeyKind::Chunk, &[key(1)]).await.unwrap(), [true]);
            drop(elsewhere);
            let next = writer_on(dir.path()).await;
            next.put(KeyKind::Chunk, DIMS, &[(key(3), v([0.0, 0.0, 1.0, 0.0]))])
                .await
                .unwrap();
            assert_eq!(r.has(KeyKind::Chunk, &[key(3)]).await.unwrap(), [true]);
        })
    })
    .unwrap();
}

/// Pattern D. A refused writer waits for the holder's release, with no clock: `writer_released` ends when the holder's
/// cache is gone, and not before.
#[test]
fn a_refused_writer_is_told_when_the_holder_lets_go() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let w = writer_on(dir.path()).await;
            let file = w.path().to_path_buf();
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            let waiter = saman::spawn_thread("cache-writer-wait", move |b2| {
                let released = VectorCache::writer_released(b2, &file).is_ok();
                saman::delivered(tx.send(released).map_err(|_| ()), "the release is told");
            })
            .unwrap();
            // the holder still holds the lock: nothing is told before it lets go
            assert!(rx.try_recv().is_err(), "told while the writer was held");
            w.shutdown(b);
            let told = stund::real::timeout(Duration::from_secs(10), rx).await;
            assert!(
                told.expect("not told after the holder let go").unwrap(),
                "the wait failed"
            );
            saman::join(b, waiter).unwrap();
        })
    })
    .unwrap();
}

/// Pattern D (the hub's stop). A cache that was closed gives its writer lock up at once, whoever still holds a clone of
/// it: the next hub's writer is let in, and the closed cache answers `Closed` (it never writes again).
#[test]
fn a_closed_cache_frees_its_writer_lock_while_a_clone_is_still_held() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let old = Arc::new(writer_on(dir.path()).await);
        let held = old.clone();
        old.close().await;
        assert!(held.is_closed());
        let next = crate::open_writer_on(dir.path(), &fp('a'), REC)
            .await
            .unwrap_or_else(|e| panic!("the next writer was refused after the close: {e}"));
        next.put(KeyKind::Chunk, DIMS, &[(key(1), v([1.0, 0.0, 0.0, 0.0]))])
            .await
            .unwrap();
        assert!(
            held.put(KeyKind::Chunk, DIMS, &[(key(2), v([0.0, 1.0, 0.0, 0.0]))])
                .await
                .is_err(),
            "a closed cache never writes again"
        );
    })
}

/// Four chunk vectors, keys 1 to 4, written in that order (so 4 is the most recently used).
async fn four(c: &VectorCache) {
    for n in 1..=4u8 {
        c.put(
            KeyKind::Chunk,
            DIMS,
            &[(key(n), v([f32::from(n), 1.0, 0.0, 0.0]))],
        )
        .await
        .unwrap();
    }
}

async fn kept(c: &VectorCache) -> Vec<bool> {
    c.has(KeyKind::Chunk, &[key(1), key(2), key(3), key(4)])
        .await
        .unwrap()
}

/// Pattern D (Task 13). Every key a live holder holds survives a collection with no room at all for the rest.
#[test]
fn held_keys_survive_collect() {
    saman::block_on_current(async {
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = writer_on(dir.path()).await;
        four(&c).await;
        c.hold(
            "s1",
            root.path(),
            KeyKind::Chunk,
            &[key(1), key(2)],
            &[],
            1000,
        )
        .await
        .unwrap();
        c.hold("s2", root.path(), KeyKind::Chunk, &[key(2)], &[], 1000)
            .await
            .unwrap();
        assert_eq!(
            c.referenced(KeyKind::Chunk, &[key(1), key(2), key(3), key(4)])
                .await
                .unwrap(),
            [true, true, false, false]
        );
        assert_eq!(c.live_bytes().await.unwrap(), 2 * ROW);
        assert_eq!(c.collect(0).await.unwrap(), 2);
        assert_eq!(kept(&c).await, [true, true, false, false]);
        // a holder lets one go: the other still holds key 2; key 1 is no one's
        c.hold(
            "s1",
            root.path(),
            KeyKind::Chunk,
            &[],
            &[key(1), key(2)],
            1001,
        )
        .await
        .unwrap();
        assert_eq!(c.collect(0).await.unwrap(), 1);
        assert_eq!(kept(&c).await, [false, true, false, false]);
    })
}

/// Pattern D. What a holder forgets goes at once with its vector, with no collection; a key that another holder has keeps
/// its vector, until that one forgets it too.
#[test]
fn a_forgotten_key_loses_its_vector_unless_another_holder_has_it() {
    saman::block_on_current(async {
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = writer_on(dir.path()).await;
        four(&c).await;
        for (who, keys) in [("s1", [key(1), key(2)]), ("s2", [key(2), key(3)])] {
            c.hold(who, root.path(), KeyKind::Chunk, &keys, &[], 1000)
                .await
                .unwrap();
        }
        let gone = c.forget("s1", KeyKind::Chunk, &[key(1), key(2)]).await;
        assert_eq!(gone.unwrap(), 1);
        assert_eq!(kept(&c).await, [false, true, true, true]);
        assert!(c.held("s1", KeyKind::Chunk).await.unwrap().is_empty());
        let gone = c.forget("s2", KeyKind::Chunk, &[key(2)]).await;
        assert_eq!(gone.unwrap(), 1);
        assert_eq!(kept(&c).await, [false, false, true, true]);
    })
}

/// Pattern D (Task 13, MP-7). Of the keys nobody holds the most recently used stay, up to the cap in bytes; a key a
/// holder just let go counts as just used. The default cap is twice the held bytes, and at least 1 GiB.
#[test]
fn unheld_keys_go_lru_beyond_the_cap() {
    saman::block_on_current(async {
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = writer_on(dir.path()).await;
        four(&c).await;
        c.hold("s1", root.path(), KeyKind::Chunk, &[key(1)], &[], 1000)
            .await
            .unwrap();
        c.hold("s1", root.path(), KeyKind::Chunk, &[], &[key(1)], 1001)
            .await
            .unwrap();
        assert_eq!(c.live_bytes().await.unwrap(), 0);
        assert_eq!(c.collect(2 * ROW).await.unwrap(), 2, "two rows fit");
        assert_eq!(
            kept(&c).await,
            [true, false, false, true],
            "the one let go last and the newest"
        );
        assert_eq!(
            c.collect(2 * ROW).await.unwrap(),
            0,
            "a second pass takes nothing"
        );
        assert_eq!(default_cap(0), MIN_CAP);
        assert_eq!(default_cap(MIN_CAP), 2 * MIN_CAP);
        assert_eq!(default_cap(10), MIN_CAP);
    })
}

/// Pattern D (Task 13, MP-21). A repo store that is closed (it has not refreshed for a long time) still protects its
/// keys while its checkout is there, and so does a store that never refreshed under this cache but is registered.
#[test]
fn closed_repo_still_protects_until_gone() {
    saman::block_on_current(async {
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = writer_on(dir.path()).await;
        four(&c).await;
        c.hold("s1", root.path(), KeyKind::Chunk, &[key(1)], &[], 1000)
            .await
            .unwrap();
        c.register("s2").await.unwrap();
        c.register("s1").await.unwrap();
        let much_later = 1000 + 100 * IDLE.as_millis() as i64;
        assert_eq!(c.release_gone(much_later, IDLE).await.unwrap(), 0);
        c.collect(0).await.unwrap();
        assert_eq!(kept(&c).await, [true, false, false, false]);
        // the checkout goes: past the idle time its keys are no one's
        let gone = root.path().to_path_buf();
        drop(root);
        assert!(!eitri::fs::present_async(&gone).await);
        assert_eq!(c.release_gone(much_later, IDLE).await.unwrap(), 1);
        assert_eq!(
            c.release_gone(much_later, IDLE).await.unwrap(),
            0,
            "s2, registered with no root yet, stays"
        );
        c.collect(0).await.unwrap();
        assert_eq!(kept(&c).await, [false, false, false, false]);
    })
}

/// Pattern D (Task 13, MP-21; the time is given). A checkout that is gone keeps protecting its keys until it has not
/// refreshed for the idle time, then stops; a refresh from a checkout there again makes it a live holder again.
#[test]
fn gone_checkout_stops_protecting_after_tree_idle() {
    saman::block_on_current(async {
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = writer_on(dir.path()).await;
        four(&c).await;
        let at = 5_000;
        c.hold("s1", root.path(), KeyKind::Chunk, &[key(1)], &[], at)
            .await
            .unwrap();
        let path = root.path().to_path_buf();
        drop(root);
        let idle = IDLE.as_millis() as i64;
        assert_eq!(c.release_gone(at + idle - 1, IDLE).await.unwrap(), 0);
        assert_eq!(
            c.referenced(KeyKind::Chunk, &[key(1)]).await.unwrap(),
            [true]
        );
        assert_eq!(c.release_gone(at + idle, IDLE).await.unwrap(), 1);
        assert_eq!(
            c.referenced(KeyKind::Chunk, &[key(1)]).await.unwrap(),
            [false]
        );
        // the checkout comes back and refreshes: live again before anything was collected
        eitri::fs::create_dir_all_async(&path).await.unwrap();
        c.hold("s1", &path, KeyKind::Chunk, &[], &[], at + idle + 1)
            .await
            .unwrap();
        assert_eq!(
            c.referenced(KeyKind::Chunk, &[key(1)]).await.unwrap(),
            [true]
        );
        eitri::fs::remove_dir_all_async(&path).await.unwrap();
        assert_eq!(c.release_gone(at + 3 * idle, IDLE).await.unwrap(), 1);
        c.collect(0).await.unwrap();
        assert_eq!(kept(&c).await, [false, false, false, false]);
    })
}

/// The key of vector N (more than 255 of them).
fn key16(n: u16) -> [u8; 32] {
    let mut k = [0u8; 32];
    k[..2].copy_from_slice(&n.to_le_bytes());
    k
}

/// Vector N of a corpus whose every value is positive (the case where sign bits around zero are all ones).
fn positive(n: u16) -> [f32; 4] {
    [
        0.5 + f32::from(n % 5) * 0.01,
        0.2 + f32::from(n % 7) * 0.01,
        0.9 - f32::from(n % 4) * 0.02,
        0.1 + f32::from(n % 3) * 0.01,
    ]
}

/// The sign bits of a stored row (the first byte of `vec`; four dimensions).
fn bits_of(c: &QuantRow) -> u8 {
    c.vec[0] & 0b1111
}

/// Binarizing around zero keeps nothing of a corpus whose values are all positive; around the corpus mean it keeps
/// half. The first `CENTRE_SAMPLE` chunk vectors written make the centre (their mean), once; from then every stored
/// vector's sign bits, the ones already there and the ones that come (a pack's, a server's, `put`'s), are around it.
#[test]
fn the_centre_is_the_mean_of_the_first_sample_and_every_sign_bit_follows_it() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let c = writer_on(dir.path()).await;
        let before: Vec<_> = (0..255u16).map(|n| (key16(n), v(positive(n)))).collect();
        c.put(KeyKind::Chunk, DIMS, &before).await.unwrap();
        assert_eq!(
            c.centre().await.unwrap(),
            None,
            "255 vectors are not the sample"
        );
        let first = c.get(KeyKind::Chunk, &[key16(0)]).await.unwrap();
        assert_eq!(
            bits_of(&first[0]),
            0b1111,
            "around zero every bit of a positive vector is set"
        );
        // the 256th vector makes the centre
        c.put(KeyKind::Chunk, DIMS, &[(key16(255), v(positive(255)))])
            .await
            .unwrap();
        let centre = c.centre().await.unwrap().expect("the sample is in");
        assert!((0.5..0.55).contains(&centre[0]), "{centre:?}");
        assert!((centre[2] - 0.87).abs() < 0.01, "{centre:?}");
        assert_eq!(
            hrafn::cache::quantize_around(&positive(0), Some(&centre)).0[0] & 0b1111,
            0b0100,
            "the first vector is above the mean in dim 2 alone"
        );
        // the vectors already there have their bits around it, as `quantize_around` gives them
        let want = hrafn::cache::quantize_around(&positive(0), Some(&centre)).0[0] & 0b1111;
        let got = c.get(KeyKind::Chunk, &[key16(0)]).await.unwrap();
        assert_eq!(bits_of(&got[0]), want);
        assert_ne!(
            bits_of(&got[0]),
            0b1111,
            "the bits tell the vector from the mean again"
        );
        // one that comes later, in the stored form of another source (bits around zero), is taken around it too
        c.put_quantized(KeyKind::Chunk, &[stored(key16(300), positive(0))])
            .await
            .unwrap();
        let late = c.get(KeyKind::Chunk, &[key16(300)]).await.unwrap();
        assert_eq!(bits_of(&late[0]), want);
        // and it is made once: more vectors do not move it
        c.put(
            KeyKind::Chunk,
            DIMS,
            &[(key16(301), v([9.0, 9.0, 9.0, 9.0]))],
        )
        .await
        .unwrap();
        assert_eq!(c.centre().await.unwrap(), Some(centre));
    })
}

/// The eval measures centring both ways (`eval run --no-centre`): a cache told not to centre keeps its sign bits around
/// zero and makes no centre whatever the sample, and one told to again takes the centre from the next write.
#[test]
fn centring_can_be_turned_off_for_a_cache_and_on_again() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let c = writer_on(dir.path()).await;
        c.set_centring(false).await.unwrap();
        let rows: Vec<_> = (0..300u16).map(|n| (key16(n), v(positive(n)))).collect();
        c.put(KeyKind::Chunk, DIMS, &rows).await.unwrap();
        assert_eq!(c.centre().await.unwrap(), None, "no centre was made");
        let got = c.get(KeyKind::Chunk, &[key16(0)]).await.unwrap();
        assert_eq!(bits_of(&got[0]), 0b1111, "the bits stay around zero");
        c.set_centring(true).await.unwrap();
        c.put(KeyKind::Chunk, DIMS, &[(key16(300), v(positive(300)))])
            .await
            .unwrap();
        assert!(
            c.centre().await.unwrap().is_some(),
            "the next write makes the centre"
        );
    })
}

/// A query's sign bits are taken around the same centre, its int8 values and scale are not touched; with no centre (or
/// one of another size) it is `quantize`.
#[test]
fn a_query_is_quantized_around_the_centre() {
    let x = [0.5, 0.2, 0.9, 0.1];
    assert_eq!(
        hrafn::cache::quantize_around(&x, None),
        urdr::graph::search::vec::quantize(&x)
    );
    assert_eq!(
        hrafn::cache::quantize_around(&x, Some(&[1.0, 2.0])),
        urdr::graph::search::vec::quantize(&x)
    );
    let (bits, ints, scale) = hrafn::cache::quantize_around(&x, Some(&[0.4, 0.3, 0.8, 0.2]));
    let (_, ints0, scale0) = urdr::graph::search::vec::quantize(&x);
    assert_eq!(bits[0] & 0b1111, 0b0101, "above the centre: dims 0 and 2");
    assert_eq!((ints, scale), (ints0, scale0));
}
