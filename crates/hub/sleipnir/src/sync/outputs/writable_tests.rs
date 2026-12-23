//! test-pattern: pool (D): the walk that gives a released folder's files their write bits runs after the job, as a step of
//! the folder's record, never at the lend.

use super::tests::{done, key, pool, source, staged, target, write};
use super::{BorrowError, Role};
use crate::sync::register::Register;
use forseti::disk::folder::Phase;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn set_mode(b: &saman::Blocking, p: &Path, mode: u32) {
    eitri::fs::set_permissions(b, p, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(b: &saman::Blocking, p: &Path) -> u32 {
    eitri::fs::metadata(b, p).unwrap().permissions().mode() & 0o777
}

fn phase(b: &saman::Blocking, root: &Path, id: &str) -> Phase {
    Register::open(b, root)
        .unwrap()
        .folder(id)
        .map(|f| f.phase)
        .unwrap()
}

/// A folder of the stage `one` (the stage of `Pool::borrow`) with a read-only folder and file in it, as a tool that copies
/// a read-only input leaves them; the lease is released at once.
fn released_read_only(
    b: &saman::Blocking,
    p: &mut super::Pool,
    k: &super::PoolSlot,
) -> (String, std::path::PathBuf) {
    let l = staged(b, p, k, "w1", "one");
    let (id, data) = (l.id.clone(), l.path.clone());
    write(b, &data, "sub/f.rs", "x");
    set_mode(b, &data.join("sub/f.rs"), 0o400);
    set_mode(b, &data.join("sub"), 0o500);
    done(b, p, l, "w1");
    // what the serve does after the release
    p.owe_writable(b, &id).unwrap();
    (id, data)
}

// [D] (the lend walk of 2026-12-19: a stat and chmod of every entry of a large folder before each job) A lend changes the
// mode of nothing: a folder with read-only folders in it is lent as it is, and the job's own tool deals with them.
#[test]
fn a_lend_changes_no_mode_up_front() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let k = key(Role::Author, None);
        let (_, data) = released_read_only(b, &mut p, &k);
        p.settle_writable(b);
        set_mode(b, &data.join("sub"), 0o500);
        set_mode(b, &data.join("sub/f.rs"), 0o400);
        let (src, tree) = source(b, &[("a.rs", "1")]);
        let l = p.borrow(b, &k, &target(), src.path(), "w2", &tree).unwrap();
        assert_eq!(l.path, data, "the stage's own folder is lent");
        assert_eq!(mode(b, &data.join("sub")), 0o500, "no walk at the lend");
        assert_eq!(mode(b, &data.join("sub/f.rs")), 0o400);
    })
    .unwrap();
}

// [D] A released folder is owed its walk: it is settling in the record and lent to no job until the walk ends; the walk
// gives the write bits to what is under it, and the folder is free again with its content as the release left it.
#[test]
fn a_released_folder_is_settling_until_its_walk_ends() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let k = key(Role::Author, None);
        let (id, data) = released_read_only(b, &mut p, &k);
        assert_eq!(phase(b, root.path(), &id), Phase::Settling);
        let (src, tree) = source(b, &[("a.rs", "1")]);
        assert!(
            matches!(
                p.borrow(b, &k, &target(), src.path(), "w2", &tree),
                Err(BorrowError::Busy(_))
            ),
            "the one folder is not lent while its walk is owed"
        );
        assert_eq!(
            mode(b, &data.join("sub")),
            0o500,
            "the release walked nothing"
        );
        let content = Register::open(b, root.path())
            .unwrap()
            .folder(&id)
            .unwrap()
            .content;
        let settled = p.settle_writable(b);
        assert_eq!(
            settled.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
            [id.as_str()]
        );
        assert_eq!(phase(b, root.path(), &id), Phase::Free);
        assert_eq!(mode(b, &data.join("sub")) & 0o700, 0o700);
        assert_eq!(mode(b, &data.join("sub/f.rs")) & 0o200, 0o200);
        let after = Register::open(b, root.path()).unwrap().folder(&id).unwrap();
        assert_eq!(after.content, content, "the walk changes modes only");
        assert!(
            p.borrow(b, &k, &target(), src.path(), "w2", &tree).is_ok(),
            "lent after the walk"
        );
    })
    .unwrap();
}

// [D] A runner that stopped in the middle of the owed walk leaves the folder settling (the walk is owed still): the restart
// does not call it free, and the walk after it ends it.
#[test]
fn a_restart_leaves_the_walk_owed() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let k = key(Role::Author, None);
        let (id, data) = released_read_only(b, &mut p, &k);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        assert_eq!(phase(b, root.path(), &id), Phase::Settling);
        p.settle_writable(b);
        assert_eq!(phase(b, root.path(), &id), Phase::Free);
        assert_eq!(mode(b, &data.join("sub")) & 0o700, 0o700);
    })
    .unwrap();
}

// [D] (2026-12-23, after an install: a build script copied its vendored file over the read-only copy that a stopped job had
// left, "Permission denied") A job that died with its runner had no release: the restart owes its folder the same walk, and
// no job takes the folder before it.
#[test]
fn a_restart_owes_the_folder_of_a_dead_job_its_walk() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 1);
        let k = key(Role::Author, None);
        let l = staged(b, &mut p, &k, "w1", "one");
        let (id, data) = (l.id.clone(), l.path.clone());
        write(b, &data, "sub/f.rs", "x");
        set_mode(b, &data.join("sub/f.rs"), 0o400);
        drop(l);
        assert_eq!(phase(b, root.path(), &id), Phase::Lent);
        let mut reg = Register::open(b, root.path()).unwrap();
        crate::sync::guard::restart(b, &mut reg);
        assert_eq!(phase(b, root.path(), &id), Phase::Settling);
        p.settle_writable(b);
        assert_eq!(phase(b, root.path(), &id), Phase::Free);
        assert_eq!(mode(b, &data.join("sub/f.rs")) & 0o200, 0o200);
    })
    .unwrap();
}
