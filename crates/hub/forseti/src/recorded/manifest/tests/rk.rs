//! Recorded keys: entries and `holds`.

use proptest::prelude::*;

use super::super::*;

fn f(path: &str, mode: u32, blob: &str) -> TreeFile {
    TreeFile::new(path, mode, blob)
}

fn holds(entries: &[Entry], files: &[TreeFile]) -> bool {
    TreeIndex::of(files).holds(entries)
}

/// The reference: the digest of the names and modes directly under PATH, by a plain scan of the whole listing (no index).
fn scan_digest(path: &str, files: &[TreeFile]) -> String {
    let prefix = match path {
        "" | "." => String::new(),
        p => format!("{}/", p.trim_end_matches('/')),
    };
    let mut children: BTreeMap<&str, u32> = BTreeMap::new();
    for t in files {
        let Some(rest) = t.path.strip_prefix(prefix.as_str()) else {
            continue;
        };
        match rest.split_once('/') {
            Some((dir, _)) => {
                children.insert(dir, 0o040000);
            }
            None => {
                children.insert(rest, t.mode.unwrap_or(0));
            }
        }
    }
    digest_of(&children)
}

fn tree() -> Vec<TreeFile> {
    vec![
        f("a/x.txt", 0o100644, "b1"),
        f("a/y.sh", 0o100755, "b2"),
        f("a/sub/z", 0o100644, "b3"),
        f("ln", 0o120000, "b4"),
        f("top", 0o100644, "b5"),
    ]
}

fn read(path: &str, kind: ReadKind) -> Read {
    Read {
        path: path.into(),
        kind,
    }
}

// [D] pure: a read of a path that the listing does not hold is absent (Q5), and it must stay absent
#[test]
fn a_job_made_path_is_absent() {
    let e = entries(&[read("target/made", ReadKind::Content)], &tree()).unwrap();
    assert_eq!(
        e,
        [Entry::Absent {
            path: "target/made".into()
        }]
    );
    assert!(holds(&e, &tree()));
    let mut with = tree();
    with.push(f("target/made", 0o100644, "b9"));
    assert!(!holds(&e, &with));
}

// R10: the index gives each directory's digest from its own children, once per tree: the same text as the listing's scan
// for every directory, the root, an absent one and a trailing slash
#[test]
fn the_index_digest_equals_the_listing_digest_for_every_directory() {
    let files = tree();
    let idx = TreeIndex::of(&files);
    for p in ["", ".", "a", "a/", "a/sub", "nowhere", "top"] {
        assert_eq!(idx.dir_digest(p), scan_digest(p, &files), "{p:?}");
    }
    assert_ne!(idx.dir_digest("a"), idx.dir_digest("a/sub"));
}

// [D] pure: an exists read of a directory is an `IsDir` entry, and a new file in it does not miss (Q1)
#[test]
fn an_exists_read_gives_isdir_and_ignores_new_files_in_it() {
    let e = entries(&[read("a", ReadKind::Exists)], &tree()).unwrap();
    assert_eq!(e, [Entry::IsDir { path: "a".into() }]);
    let mut with = tree();
    with.push(f("a/new", 0o100644, "n"));
    assert!(holds(&e, &with));
    let without: Vec<TreeFile> = tree()
        .into_iter()
        .filter(|t| !t.path.starts_with("a/"))
        .collect();
    assert!(!holds(&e, &without));
}

// [D] pure: a new file in a listed directory misses its directory entry
#[test]
fn a_new_file_in_a_listed_dir_misses_its_dir_entry() {
    let e = entries(&[read("a", ReadKind::List)], &tree()).unwrap();
    assert!(matches!(e[0], Entry::Dir { .. }));
    assert!(holds(&e, &tree()));
    let mut with = tree();
    with.push(f("a/new", 0o100644, "n"));
    assert!(!holds(&e, &with));
    let mut moded = tree();
    moded[0].mode = Some(0o100755);
    assert!(!holds(&e, &moded));
}

// [D] pure: an executable bit changes the entry's identity (review M2)
#[test]
fn a_mode_change_misses_its_file_entry() {
    let e = entries(&[read("a/x.txt", ReadKind::Content)], &tree()).unwrap();
    assert!(holds(&e, &tree()));
    let mut moded = tree();
    moded[0].mode = Some(0o100755);
    assert!(!holds(&e, &moded));
}

// [D] pure: a link that points elsewhere has another blob (the link text) and misses (review M2)
#[test]
fn a_symlink_retarget_misses() {
    let e = entries(&[read("ln", ReadKind::Content)], &tree()).unwrap();
    assert!(holds(&e, &tree()));
    let mut moved = tree();
    moved[3].blob = "other-text".into();
    assert!(!holds(&e, &moved));
}

// [D] pure: a listing with no modes is the old format: no entries
#[test]
fn an_old_listing_gives_no_entries() {
    let mut old = tree();
    old[0].mode = None;
    assert_eq!(
        entries(&[read("top", ReadKind::Content)], &old),
        Err(NoTraceReason::OldListing)
    );
}

fn arb_tree() -> impl Strategy<Value = Vec<TreeFile>> {
    prop::collection::btree_map("[a-c](/[a-c]){0,2}", (0..3u32, "[0-9a-f]{4}"), 0..12).prop_map(
        |m| {
            let mut seen: Vec<TreeFile> = vec![];
            for (path, (m, blob)) in m {
                // a path cannot be both a file and a directory
                if seen.iter().any(|t| {
                    t.path.starts_with(&format!("{path}/"))
                        || path.starts_with(&format!("{}/", t.path))
                }) {
                    continue;
                }
                let mode = [0o100644, 0o100755, 0o120000][m as usize];
                seen.push(TreeFile::new(path, mode, blob));
            }
            seen
        },
    )
}

fn arb_reads() -> impl Strategy<Value = Vec<Read>> {
    prop::collection::vec(
        ("[a-c](/[a-c]){0,2}", 0..4u8).prop_map(|(path, k)| Read {
            path,
            kind: [
                ReadKind::Content,
                ReadKind::Stat,
                ReadKind::List,
                ReadKind::Exists,
            ][k as usize],
        }),
        0..8,
    )
}

proptest! {
    // [D] pure: recording and then checking the same tree always holds
    #[test]
    fn recording_then_checking_the_same_tree_always_holds(files in arb_tree(), reads in arb_reads()) {
        let e = entries(&reads, &files).unwrap();
        prop_assert!(holds(&e, &files));
    }

    // [D] pure: a hit only when each read path has the same id: changing one file read as content misses, and a tree
    // that agrees on every read path holds
    #[test]
    fn a_hit_only_when_each_entry_has_the_same_id(files in arb_tree(), reads in arb_reads(), flip in 0usize..12) {
        let e = entries(&reads, &files).unwrap();
        let mut other = files.clone();
        if other.is_empty() {
            return Ok(());
        }
        let i = flip % other.len();
        other[i].blob.push('x');
        let changed = other[i].path.clone();
        let read_it = e.iter().any(|x| matches!(x, Entry::File { path, .. } if *path == changed));
        prop_assert_eq!(holds(&e, &other), !read_it);
    }
}
