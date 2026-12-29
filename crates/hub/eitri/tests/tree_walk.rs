//! `tree_blocks`: the one walk that sizes a tree (runner disk spec §12).

use std::cell::Cell;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, symlink};

use eitri::tree_blocks;

fn blocks(p: &std::path::Path) -> u64 {
    std::fs::symlink_metadata(p).unwrap().blocks() * 512
}

#[test]
fn a_link_is_counted_as_a_link_and_not_followed() {
    saman::entry(|b| {
        let outside = tempfile::tempdir().unwrap();
        let big = outside.path().join("big");
        std::fs::write(&big, vec![7u8; 1 << 20]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("small"), b"x").unwrap();
        symlink(&big, root.join("to-big")).unwrap();
        symlink(outside.path(), root.join("to-dir")).unwrap();
        let want = blocks(&root)
            + blocks(&root.join("small"))
            + blocks(&root.join("to-big"))
            + blocks(&root.join("to-dir"));
        let got = tree_blocks(b, &root, &|| false).unwrap();
        assert!(got.complete);
        assert_eq!(got.bytes, want);
        assert!(got.bytes < 1 << 20, "the link's target was counted");
        // a root that is gone is empty, not an error
        let gone = tree_blocks(b, &dir.path().join("gone"), &|| false).unwrap();
        assert_eq!((gone.bytes, gone.complete), (0, true));
    })
    .unwrap();
}

// [D] the walk spends one unit of the control plane's work meter for each entry it reads (prevention D, the scale check):
// a walk on a marked thread counts the tree, a walk off it counts nothing
#[test]
fn a_walk_on_a_marked_thread_spends_one_unit_per_entry() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        for d in 0..3 {
            let sub = root.join(format!("d{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..5 {
                std::fs::write(sub.join(format!("f{f}")), b"x").unwrap();
            }
        }
        tree_blocks(b, &root, &|| false).unwrap();
        assert_eq!(saman::plane::turn_spent(), 0, "off the plane");
        let plane = saman::plane::enter("owner");
        tree_blocks(b, &root, &|| false).unwrap();
        let spent = saman::plane::turn_spent();
        drop(plane);
        // 3 folders and 15 files
        assert_eq!(spent, 18);
    })
    .unwrap();
}

#[test]
fn the_budget_stops_the_walk_incomplete() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        for d in 0..4 {
            let sub = root.join(format!("d{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..8 {
                std::fs::write(sub.join(format!("f{f}")), vec![1u8; 8192]).unwrap();
            }
        }
        let all = tree_blocks(b, &root, &|| false).unwrap();
        assert!(all.complete);
        assert!(all.bytes >= 32 * 8192);
        let asked = Cell::new(0u32);
        let part = tree_blocks(b, &root, &|| {
            asked.set(asked.get() + 1);
            asked.get() > 3
        })
        .unwrap();
        assert!(!part.complete);
        assert!(part.bytes < all.bytes);
    })
    .unwrap();
}

#[test]
fn sparse_files_count_their_blocks() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("sparse");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[9u8; 4096]).unwrap();
        f.seek(SeekFrom::Start(1 << 30)).unwrap();
        f.write_all(&[9u8; 4096]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let got = tree_blocks(b, &root, &|| false).unwrap();
        assert!(got.complete);
        assert_eq!(got.bytes, blocks(&root) + blocks(&path));
        assert!(got.bytes > 0);
        assert!(
            got.bytes < 1 << 24,
            "the file's length was counted, not its blocks"
        );
    })
    .unwrap();
}

/// The link-count walk: a file counts when its number of names is in the set. A file with one name, one with two (a copy
/// and its blob) and one with three (two copies and the blob) each count under exactly the walks that name them.
#[test]
fn the_links_walk_counts_a_file_by_its_names() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (own, other) = (dir.path().join("own"), dir.path().join("other"));
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&other).unwrap();
        for (name, byte) in [("one", 1u8), ("two", 2), ("three", 3)] {
            std::fs::write(own.join(name), vec![byte; 1 << 20]).unwrap();
        }
        std::fs::hard_link(own.join("two"), other.join("two")).unwrap();
        std::fs::hard_link(own.join("three"), other.join("three")).unwrap();
        std::fs::hard_link(own.join("three"), other.join("three2")).unwrap();
        let (dirb, f) = (blocks(&own), |n: &str| blocks(&own.join(n)));
        let walk = |l| {
            eitri::tree_blocks_links(b, &own, &|| false, l)
                .unwrap()
                .bytes
        };
        assert_eq!(walk(eitri::Links::UpTo(1)), dirb + f("one"));
        assert_eq!(walk(eitri::Links::UpTo(2)), dirb + f("one") + f("two"));
        assert_eq!(
            walk(eitri::Links::UpTo(3)),
            dirb + f("one") + f("two") + f("three")
        );
        assert_eq!(walk(eitri::Links::Except(2)), dirb + f("one") + f("three"));
    })
    .unwrap();
}

// [D] A file with a name in two trees, and with two names in one of them: with one record of what was counted, the walks of
// both kinds count it one time, in the tree that comes first. A file with one name counts where it is.
#[test]
fn a_file_of_many_names_counts_once_in_the_first_tree() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (first, then) = (dir.path().join("first"), dir.path().join("then"));
        for (d, own) in [(&first, 1u8), (&then, 2)] {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join("own"), vec![own; 1 << 20]).unwrap();
        }
        std::fs::write(first.join("both"), vec![3u8; 1 << 20]).unwrap();
        std::fs::hard_link(first.join("both"), first.join("again")).unwrap();
        std::fs::hard_link(first.join("both"), then.join("both")).unwrap();
        let own = |d: &std::path::Path| blocks(d) + blocks(&d.join("own"));
        let mut seen = eitri::FilesSeen::default();
        let mut walk = |d: &std::path::Path| {
            let size = eitri::tree_blocks_once(b, d, &|| false, &mut seen).unwrap();
            assert!(size.complete);
            size.bytes
        };
        assert_eq!(walk(&first), own(&first) + blocks(&first.join("both")));
        assert_eq!(walk(&then), own(&then));
        let mut seen = eitri::FilesSeen::default();
        let [one, two] = [&first, &then].map(|d| {
            let e = eitri::tree_extents_once(d, 1000, &|| false, &mut seen).unwrap();
            (e.mapped, e.exclusive + e.shared)
        });
        // a file system with no extent map says so, and the caller counts the blocks
        if one.0 && two.0 {
            assert!((2 << 20..3 << 20).contains(&one.1), "{one:?}");
            assert!((1 << 20..2 << 20).contains(&two.1), "{two:?}");
        }
    })
    .unwrap();
}
