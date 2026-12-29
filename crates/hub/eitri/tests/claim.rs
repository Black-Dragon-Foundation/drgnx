//! `claim`: a shared lock on a path that shows a live holder, and the probe that tells it from a dead one.
//! test-pattern: [D] tmpfs root with real `flock`s.

use std::time::Duration;

use eitri::claim::{self, Probe};

/// [D] (runner disk owners design, test 27) A claim holds the inode it locked: when the path is removed and made again,
/// the claim does not name the new path (a holder never counts a lock on an unlinked inode), and `take` refuses a path
/// that was replaced between its open and its check by the same comparison.
#[test]
fn a_claim_on_a_replaced_path_is_refused() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claim");
        let held = claim::take(b, &path).unwrap();
        assert!(held.names(&path).unwrap(), "the path it locked");
        std::fs::remove_file(&path).unwrap();
        assert!(!held.names(&path).unwrap(), "a removed path is not named");
        std::fs::write(&path, b"").unwrap();
        assert!(
            !held.names(&path).unwrap(),
            "a new file at the path is not the locked inode"
        );
        assert_eq!(
            claim::probe(b, &path).unwrap(),
            Probe::Dead,
            "the new file is not claimed by the old inode"
        );
    })
    .unwrap();
}

/// [D] A live claim is seen by a probe, a second shared claim is allowed, and the lock goes with the claim.
#[test]
fn a_probe_sees_a_live_claim_and_a_dead_one_and_a_missing_path() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claim");
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Gone);
        let a = claim::take(b, &path).unwrap();
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Live);
        let second = claim::take(b, &path).unwrap();
        drop(a);
        assert_eq!(
            claim::probe(b, &path).unwrap(),
            Probe::Live,
            "one still holds"
        );
        drop(second);
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Dead);
    })
    .unwrap();
}

/// [D] A directory is claimed as a file is, with no write access needed.
#[test]
fn a_directory_can_be_claimed() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("artifact");
        std::fs::create_dir(&folder).unwrap();
        let held = claim::take(b, &folder).unwrap();
        assert_eq!(claim::probe(b, &folder).unwrap(), Probe::Live);
        drop(held);
        assert_eq!(claim::probe(b, &folder).unwrap(), Probe::Dead);
    })
    .unwrap();
}

/// [D] (the decision of who makes: a claim taken alone) A second maker of any kind finds the path busy while the first
/// holds it alone; a probe sees it live; once it is let go, the next one takes it.
#[test]
fn a_claim_taken_alone_is_the_one_decision_of_who_makes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("make");
        let first = claim::take_alone(b, &path).unwrap();
        assert!(matches!(
            claim::take_alone(b, &path),
            Err(claim::ClaimError::Busy)
        ));
        assert!(matches!(
            claim::take(b, &path),
            Err(claim::ClaimError::Busy)
        ));
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Live);
        drop(first);
        assert!(claim::take_alone(b, &path).is_ok());
    })
    .unwrap();
}

/// [D] A claim kept on exec has no close-on-exec flag: the program the process execs holds the lock.
#[test]
fn a_claim_kept_on_exec_survives_the_exec() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("writer");
        let held = claim::hold(b, &path).unwrap();
        assert!(
            held.closes_on_exec().unwrap(),
            "a lock goes at an exec unless it is kept"
        );
        held.keep_on_exec().unwrap();
        assert!(
            !held.closes_on_exec().unwrap(),
            "the held lock's file stays open through an exec"
        );
    })
    .unwrap();
}

/// [D] (a mirror's one writer, gate c47-all2 of 2026-12-21) A held path is held alone: no claim of any kind is taken
/// while it lasts; a holder that comes second waits until the first lets go, then holds it.
#[test]
fn a_held_path_is_held_alone_and_the_next_holder_waits() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("writer");
        let first = claim::hold(b, &path).unwrap();
        assert!(matches!(
            claim::take(b, &path),
            Err(claim::ClaimError::Busy)
        ));
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Live);
        let p = path.clone();
        let second = saman::spawn_thread("second-holder", move |b| {
            claim::hold(b, &p).map(|_| ()).map_err(|e| e.to_string())
        })
        .unwrap();
        drop(first);
        assert_eq!(saman::join(b, second).unwrap(), Ok(()));
        assert_eq!(claim::probe(b, &path).unwrap(), Probe::Dead);
    })
    .unwrap();
}

/// [D] A wait for a held lock is bounded: it gives up as busy while the holder lives, and takes the lock once it went.
/// The waiter that gave up lets the lock go when it gets it.
#[test]
fn a_bounded_wait_for_a_held_lock_gives_up_and_takes_it_once_free() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("writer");
        let held = claim::take_alone(b, &path).unwrap();
        let gave_up = claim::hold_within(b, &path, Duration::from_millis(50));
        assert!(matches!(gave_up, Err(claim::ClaimError::Busy)));
        drop(held);
        drop(claim::hold_within(b, &path, Duration::from_secs(5)).unwrap());
    })
    .unwrap();
}
