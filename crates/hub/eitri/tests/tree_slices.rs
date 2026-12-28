//! `remove_tree_slice`: a tree removed in slices, so a caller can wait between them (runner disk spec §6.1, C22 7c).

use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;

use eitri::remove_tree_slice;

fn blocks(p: &Path) -> u64 {
    std::fs::symlink_metadata(p).unwrap().blocks() * 512
}

/// A tree of 4 folders of 8 files of 16 KiB, and a link to a folder outside it.
fn make(base: &Path, outside: &Path) -> u64 {
    let root = base.join("tree");
    let mut total = 0;
    for d in 0..4 {
        let sub = root.join(format!("d{d}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..8 {
            let p = sub.join(format!("f{f}"));
            std::fs::write(&p, vec![1u8; 16 * 1024]).unwrap();
            total += blocks(&p);
        }
        total += blocks(&sub);
    }
    symlink(outside, root.join("to-outside")).unwrap();
    total + blocks(&root.join("to-outside")) + blocks(&root)
}

#[test]
fn a_tree_goes_in_slices_of_the_budget_and_one_entry_and_a_link_is_not_followed() {
    saman::entry(|b| {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), b"kept").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let total = make(dir.path(), outside.path());
        let budget = 100_000;
        let (mut calls, mut freed) = (0, 0);
        loop {
            let s = remove_tree_slice(b, dir.path(), Path::new("tree"), budget).unwrap();
            calls += 1;
            freed += s.bytes;
            if s.done {
                break;
            }
            assert!(
                s.bytes >= budget,
                "a slice that is not the last frees the budget: {s:?}"
            );
            assert!(
                s.bytes < budget + 40_000,
                "a slice stops after the entry that passes the budget: {s:?}"
            );
            assert!(dir.path().join("tree").exists(), "more is left");
            assert!(calls < 100, "the slices do not end");
        }
        assert!(
            calls >= 4,
            "a tree of {total} bytes in slices of {budget}: {calls} calls"
        );
        assert!(!dir.path().join("tree").exists(), "the tree is gone");
        assert_eq!(freed, total, "the slices free what the tree held");
        assert!(
            outside.path().join("keep").exists(),
            "a link is removed as a link"
        );
    })
    .unwrap();
}

/// (review of the flat folder, 2026-12-28) The removal of one name of a file frees nothing while another name is left: a file
/// that has a name outside the tree is not freed, and one with two names in it is freed one time, at the last of them.
#[test]
fn a_name_of_a_file_that_has_another_name_frees_nothing() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        for name in ["kept", "twice"] {
            std::fs::write(tree.join(name), vec![1u8; 64 * 1024]).unwrap();
        }
        std::fs::hard_link(tree.join("kept"), dir.path().join("outside")).unwrap();
        std::fs::hard_link(tree.join("twice"), tree.join("again")).unwrap();
        let want = blocks(&tree) + blocks(&tree.join("twice"));
        let s = remove_tree_slice(b, dir.path(), Path::new("tree"), u64::MAX).unwrap();
        assert!(s.done, "{s:?}");
        assert_eq!(s.bytes, want);
    })
    .unwrap();
}

/// (the second review of the flat folder, 2026-12-28) A tree whose files all have another name frees nothing until its folder
/// goes. Its slices end by the number of entries, one for each 4 KiB of the budget, so the caller has its pauses there too.
#[test]
fn a_tree_of_linked_files_goes_in_slices_too() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (tree, other) = (dir.path().join("tree"), dir.path().join("other"));
        for d in [&tree, &other] {
            std::fs::create_dir(d).unwrap();
        }
        for n in 0..2000 {
            let name = format!("f{n}");
            std::fs::write(tree.join(&name), b"x").unwrap();
            std::fs::hard_link(tree.join(&name), other.join(&name)).unwrap();
        }
        let (mut slices, mut freed) = (0, 0);
        loop {
            let left = std::fs::read_dir(&tree).unwrap().count();
            let s = remove_tree_slice(b, dir.path(), Path::new("tree"), 256 << 10).unwrap();
            (slices, freed) = (slices + 1, freed + s.bytes);
            if s.done {
                break;
            }
            let gone = left - std::fs::read_dir(&tree).unwrap().count();
            assert_eq!(gone, 64, "slice {slices}: {s:?}");
            assert_eq!(s.bytes, 0, "no file was freed");
        }
        assert_eq!(slices, 2000 / 64 + 1);
        assert!(!tree.exists() && freed > 0, "the folder itself: {freed}");
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 2000);
    })
    .unwrap();
}

#[test]
fn a_tree_smaller_than_a_slice_goes_in_one_and_a_missing_one_is_not_found() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("small/x")).unwrap();
        std::fs::write(dir.path().join("small/x/f"), b"x").unwrap();
        let s = remove_tree_slice(b, dir.path(), Path::new("small"), 256 << 20).unwrap();
        assert!(s.done && s.bytes > 0, "{s:?}");
        assert!(!dir.path().join("small").exists());
        let e = remove_tree_slice(b, dir.path(), Path::new("small"), 256 << 20).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        let e = remove_tree_slice(b, dir.path(), Path::new("../x"), 1).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    })
    .unwrap();
}
