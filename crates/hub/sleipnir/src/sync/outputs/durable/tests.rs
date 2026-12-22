//! test-pattern: sandbox (D): a pool in a temp folder whose quiet-band sync writes the pool folders' own files, never the
//! pages of the jobs that run (desktop, 2026-12-22: each sync was one `syncfs` of the disk every job writes on).

use super::super::tests::{done, key, pool, source, staged, target, write};
use super::super::{Pool, Role};
use super::{sync_durable, undurable};
use crate::sync::register::Register;
use forseti::share::Method;
use std::path::Path;

/// A pool with one folder that a build's closed good layer waits in, over the folder's own files.
fn waiting(b: &saman::Blocking, root: &Path) -> (Pool, String) {
    let mut p = pool(b, root, 6);
    let first = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
    let id = first.id.clone();
    done(b, &mut p, first, "w");
    p.way = Some(Method::Overlay);
    p.stack_probe = Some(8);
    let l = lent(b, &mut p, "2");
    let (_src, tree) = source(b, &[("a.rs", "2")]);
    let upper = l.layer.clone().expect("a layer").upper;
    write(b, &upper, "built", "2");
    write(b, &upper, "deps/more", "2");
    p.release_layer(b, l, &tree, (true, None)).unwrap();
    (p, id)
}

/// A layer for a job of the stage `compile` at the tree where a.rs has the content A.
fn lent(b: &saman::Blocking, p: &mut Pool, a: &str) -> super::super::Lease {
    let (src, tree) = source(b, &[("a.rs", a)]);
    p.borrow_all(
        b,
        &[(key(Role::Author, None), target())],
        src.path(),
        ("w", "compile", "objects"),
        &tree,
    )
    .unwrap()
    .remove(0)
}

#[test]
fn a_quiet_sync_writes_the_pool_folders_own_files_and_not_the_file_system() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (_p, id) = waiting(b, root.path());
        assert_eq!(undurable(&Register::open(b, root.path()).unwrap()), 1);
        let (fs, data, commits) = (
            eitri::fs_syncs(),
            eitri::data_syncs(),
            eitri::metadata_commits(),
        );
        let (marked, _) = sync_durable(b, root.path()).unwrap();
        assert_eq!(marked, 1);
        assert_eq!(eitri::fs_syncs() - fs, 0, "no sync of the whole disk");
        assert!(eitri::data_syncs() - data >= 2, "the layer's two files");
        assert_eq!(eitri::metadata_commits() - commits, 1, "one commit");
        let reg = Register::open(b, root.path()).unwrap();
        assert!(reg.folder(&id).unwrap().known_durable());
        // what is durable is not written again
        let data = eitri::data_syncs();
        assert_eq!(sync_durable(b, root.path()).unwrap().0, 0);
        assert_eq!(eitri::data_syncs() - data, 0);
    })
    .unwrap();
}

#[test]
fn a_sync_leaves_the_open_layer_of_a_job_alone() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (mut p, id) = waiting(b, root.path());
        sync_durable(b, root.path()).unwrap();
        let job = lent(b, &mut p, "3");
        assert_eq!(job.id, id, "the job's layer is over the same folder");
        write(b, &job.layer.clone().unwrap().upper, "half", "3");
        let (fs, data) = (eitri::fs_syncs(), eitri::data_syncs());
        assert_eq!(sync_durable(b, root.path()).unwrap().0, 0);
        assert_eq!(
            (eitri::fs_syncs() - fs, eitri::data_syncs() - data),
            (0, 0),
            "the job's own writes stay in the page cache"
        );
    })
    .unwrap();
}

// A folder whose files can't all be flushed one by one is still made durable, by the one sync of the whole disk.
#[test]
fn a_folder_that_cannot_be_read_falls_back_to_the_whole_disk() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (_p, id) = waiting(b, root.path());
        let rel = id.split_once(':').unwrap().1;
        let data = root.path().join(super::super::POOL).join(rel).join("data");
        eitri::fs::remove_dir_all(b, &data).unwrap();
        let fs = eitri::fs_syncs();
        assert_eq!(sync_durable(b, root.path()).unwrap().0, 1);
        assert_eq!(eitri::fs_syncs() - fs, 1);
    })
    .unwrap();
}
