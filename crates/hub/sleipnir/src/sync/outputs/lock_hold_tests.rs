//! test-pattern: sandbox (D): a pool in a temp folder (`saman::entry`); the partition's lock taken by the test, or looked
//! at by a probe inside a slow step. The control plane never waits on a disk act (desktop, 2026-12-21 07:12-07:16Z: a
//! 62 s merge held the partition's lock, an offer's check waited on it, and the runner pulled nothing for minutes).

use super::tests::{done, key, pool, source, staged, target, write};
use super::{Pool, PoolSlot, Role};
use forseti::disk::folder::{Op, Phase};
use forseti::share::Method;
use rustix::fs::{FlockOperation, flock};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long a test waits for an answer it expects (a failure's bound, never what makes a test pass).
const WAIT: Duration = Duration::from_secs(10);

/// Whether K's partition lock is free now: another open of it takes it exclusive at once (and lets it go).
fn partition_free(b: &saman::Blocking, p: &Pool, k: &PoolSlot) -> bool {
    let gate = eitri::open_lock(b, &p.partition(k).join("lock"), 0o600).unwrap();
    flock(&gate, FlockOperation::NonBlockingLockExclusive).is_ok()
}

/// A probe that notes whether K's partition lock was free when the step ran, and the folder's phase then.
fn probe(root: &Path, k: &PoolSlot) -> (super::CopyProbe, Arc<AtomicBool>, Arc<AtomicBool>) {
    let (free, merging) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (f, m, root, k) = (free.clone(), merging.clone(), root.to_path_buf(), k.clone());
    let probe: super::CopyProbe = Arc::new(move |b, dir| {
        let p = pool(b, &root, 6);
        f.store(partition_free(b, &p, &k), Ordering::SeqCst);
        let reg = super::Register::open(b, &root)?;
        let phase = reg.folder(&p.id_of(dir)).map(|r| r.phase);
        m.store(phase == Some(Phase::Changing(Op::Merge)), Ordering::SeqCst);
        Ok(())
    });
    (probe, free, merging)
}

/// A folder of share `objects` with a good layer closed over it: its merge is owed.
fn merge_owed(b: &saman::Blocking, p: &mut Pool, k: &PoolSlot) {
    let build = staged(b, p, k, "w", "compile");
    done(b, p, build, "w");
    p.way = Some(Method::Overlay);
    let (src, tree) = source(b, &[("a.rs", "2")]);
    let layer = p
        .borrow_all(
            b,
            &[(k.clone(), target())],
            src.path(),
            ("w", "compile", "objects"),
            &tree,
        )
        .unwrap()
        .remove(0);
    write(b, &layer.layer.clone().unwrap().upper, "one", "1");
    p.release_layer(b, layer, &tree, (true, None)).unwrap();
}

// [D] An offer's check (`busy`) answers at once while a disk act holds the partition's lock: it reads the register and
// never waits on the lock (the borrow decides again under it).
#[test]
fn the_offers_check_answers_while_a_disk_act_holds_the_partition_lock() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        // a merge, a commit or a borrow holds the partition
        let gate = eitri::open_lock(b, &p.partition(&k).join("lock"), 0o600).unwrap();
        flock(&gate, FlockOperation::LockExclusive).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (at, kk) = (root.path().to_path_buf(), k.clone());
        saman::spawn_thread("busy-check", move |b| {
            let p = pool(b, &at, 6);
            annall::done(
                tx.send(p.busy(b, &kk, "compile", "objects"))
                    .map_err(|_| "gone"),
                "test",
            );
        })
        .unwrap();
        let answer = saman::recv_timeout(b, &rx, WAIT);
        assert_eq!(
            answer.ok().and_then(Result::ok),
            Some(false),
            "answered while the lock is held: its folder is free"
        );
    })
    .unwrap();
}

// [D] The settle's merge holds the partition's lock only for its record steps: while the layer's files are copied, the lock
// is free and the folder's record says `Changing(Merge)`, which keeps every borrower off it.
#[test]
fn a_merge_copies_with_the_partition_lock_free_and_the_folder_marked_merging() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        merge_owed(b, &mut p, &k);
        let (probe, free, merging) = probe(root.path(), &k);
        p.on_unlocked = Some(probe);
        assert_eq!(p.settle_layers(b).len(), 1, "the merge runs");
        assert!(
            merging.load(Ordering::SeqCst),
            "the record says the folder merges"
        );
        assert!(
            free.load(Ordering::SeqCst),
            "the copy holds no partition lock"
        );
        assert!(partition_free(b, &p, &k), "and the lock is free after it");
    })
    .unwrap();
}

// [D] A job's end (`commit`) walks its layer for the evidence with the partition's lock free: only the record steps hold it.
#[test]
fn a_release_walks_its_layer_with_the_partition_lock_free() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        let build = staged(b, &mut p, &k, "w", "compile");
        done(b, &mut p, build, "w");
        p.way = Some(Method::Overlay);
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let layer = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "compile", "objects"),
                &tree,
            )
            .unwrap()
            .remove(0);
        write(b, &layer.layer.clone().unwrap().upper, "one", "1");
        let (probe, free, _) = probe(root.path(), &k);
        p.on_unlocked = Some(probe);
        p.release_layer(b, layer, &tree, (true, None)).unwrap();
        assert!(
            free.load(Ordering::SeqCst),
            "the walk holds no partition lock"
        );
    })
    .unwrap();
}

// [D] (the audit: `select` ran the file system's probe, a real overlay mount in a process, and a view's stack mount with
// the partition's lock held, so every borrow of the partition waited for them) A follower's borrow asks what the file
// system does before the partition's lock and mounts its view's stack after it.
#[test]
fn a_borrow_probes_and_mounts_with_the_partition_lock_free() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 6);
        p.plain_seed = true;
        let k = key(Role::Author, None);
        merge_owed(b, &mut p, &k);
        let seen = Arc::new(std::sync::Mutex::new(vec![]));
        let (s, at, kk) = (seen.clone(), root.path().to_path_buf(), k.clone());
        p.on_unlocked = Some(Arc::new(move |b, _dir| {
            let free = partition_free(b, &pool(b, &at, 6), &kk);
            saman::lock(&s).push(free);
            Ok(())
        }));
        let (src, tree) = source(b, &[("a.rs", "2")]);
        let view = p
            .borrow_all_as(
                b,
                &[(k.clone(), target())],
                src.path(),
                ("w", "suite", "objects"),
                super::LeaseKind::Scratch,
                &tree,
            )
            .unwrap()
            .remove(0);
        assert!(
            view.layer.as_ref().is_some_and(|l| l.lower.is_some()),
            "the view is stacked"
        );
        let seen = saman::lock(&seen).clone();
        assert!(
            seen.len() >= 2 && seen.iter().all(|free| *free),
            "the probe and the mount each ran with the lock free: {seen:?}"
        );
        p.release_scratch(b, view).unwrap();
    })
    .unwrap();
}
