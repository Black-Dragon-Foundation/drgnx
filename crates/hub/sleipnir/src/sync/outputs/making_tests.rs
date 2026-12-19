//! A new pool folder that starts as a copy ([`super::seed`]): the register knows it before its clone starts and it ends
//! `Kept`, in one family with its seed; a copy that is cut off leaves no entry.

use super::tests::{done, key, pool, source, staged, target};
use super::{BorrowError, Pool, Role};
use crate::sync::register::Register;
use forseti::disk::state::ItemState;
use std::sync::{Arc, Mutex};

/// What the register held when a copy was about to start: (id, state) of every item.
type Seen = Arc<Mutex<Vec<(String, ItemState)>>>;

/// A pool with a build folder and a lint folder, both released, and the build folder's register id.
fn seeded(b: &saman::Blocking, root: &std::path::Path) -> (Pool, String) {
    let mut p = pool(b, root, 6);
    p.plain_seed = true;
    let k = key(Role::Author, None);
    let clippy = staged(b, &mut p, &k, "w", "lint");
    let build = staged(b, &mut p, &k, "w", "compile");
    let build_id = build.id.clone();
    done(b, &mut p, clippy, "w");
    done(b, &mut p, build, "w");
    (p, build_id)
}

/// The `nextest` stage's borrow: a new folder, a copy of the build folder.
fn copy(b: &saman::Blocking, p: &mut Pool) -> Result<super::Lease, BorrowError> {
    let (src, tree) = source(b, &[("a.rs", "1")]);
    p.borrow_all(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "suite", "objects"),
        &tree,
    )
    .map(|mut l| l.remove(0))
}

// [D] (audit F8: a new folder was cloned before its register entry existed, so a reconcile in that window recorded it as
// `unknown`) The register holds the new folder as `Making` while its clone runs, and `Held` when it is done (lent).
#[test]
fn a_folder_is_making_in_the_register_while_it_copies_its_seed_and_kept_after() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, _) = seeded(b, root.path());
        let seen: Seen = Arc::default();
        let (path, log) = (root.path().to_path_buf(), seen.clone());
        p.on_copy = Some(Arc::new(move |b, _dir| {
            *saman::lock(&log) = Register::open(b, &path)?.states();
            Ok(())
        }));
        let lease = copy(b, &mut p).unwrap();
        assert!(lease.seeded_from.is_some(), "the folder was a copy");
        let during = saman::lock(&seen).clone();
        assert!(
            during
                .iter()
                .any(|(id, s)| *id == lease.id && matches!(s, ItemState::Making)),
            "the new folder is Making when its clone starts: {during:?}"
        );
        let after = Register::open(b, root.path()).unwrap().states();
        assert!(
            after
                .iter()
                .any(|(id, s)| *id == lease.id && matches!(s, ItemState::Held { .. })),
            "and no longer Making when done (Held: it is lent): {after:?}"
        );
    })
    .unwrap();
}

// [D] A copy and its seed share extents: the register knows them as one family, so a removal counts what it frees.
#[test]
fn a_copy_and_its_seed_are_one_family_in_the_register() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, seed_id) = seeded(b, root.path());
        let lease = copy(b, &mut p).unwrap();
        let reg = Register::open(b, root.path()).unwrap();
        let family = |id: &str| reg.get(id).and_then(|(item, _)| item.family);
        assert!(family(&lease.id).is_some(), "the copy has a family");
        assert_eq!(
            family(&lease.id),
            family(&seed_id),
            "the copy and its seed are in the same one"
        );
    })
    .unwrap();
}

// [D] A copy that is cut off leaves no `Making` entry behind (a ghost the hub would count); the seed stays as it was.
#[test]
fn a_copy_that_fails_leaves_no_entry_and_the_seed_stays() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, seed_id) = seeded(b, root.path());
        let before = Register::open(b, root.path()).unwrap().states();
        p.on_copy = Some(Arc::new(|_b, _dir| {
            Err(villa::Error::refused("test: the copy is cut off"))
        }));
        assert!(copy(b, &mut p).is_err());
        let after = Register::open(b, root.path()).unwrap().states();
        assert_eq!(after, before, "the register is as it was");
        assert!(after.iter().any(|(id, _)| *id == seed_id));
    })
    .unwrap();
}
