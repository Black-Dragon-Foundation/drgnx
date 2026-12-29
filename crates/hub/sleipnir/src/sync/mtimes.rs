//! The mtimes of a job's source against the folder it borrows (docs/develop/sleipnir.md, "Stale mtimes"); used by the output
//! pool ([`super::outputs`]).

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_NOW, utimensat};

/// The mtime of a source file: seconds and nanoseconds.
pub(super) type Stamp = (i64, i64);

/// The mtime of PATH (a link itself, never what it names).
fn stamp_of(b: &saman::Blocking, path: &Path) -> Option<Stamp> {
    let m = eitri::fs::symlink_metadata(b, path).ok()?;
    Some((m.mtime(), m.mtime_nsec()))
}

/// Makes the mtimes of the SOURCE tree agree with the folder the job borrows, so the tool takes no old output for current
/// and no current output for old. A file equal to the folder's MANIFEST gets back the time it had when the folder was built
/// (TIMES: whichever checkout wrote the file since, a new slot instance among them); a file that differs, a new file, and
/// every file when there is no manifest (and the folder has files) get mtime now. Returns how many got now, and the time of
/// every file as the job will see it.
pub(super) fn sync_mtimes(
    b: &saman::Blocking,
    src: &Path,
    tree: &[(String, String)],
    (manifest, times): (Option<&BTreeMap<String, String>>, &BTreeMap<String, Stamp>),
    has_files: bool,
) -> (usize, BTreeMap<String, Stamp>) {
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW as _,
    };
    let touch_now = Timestamps {
        last_access: now,
        last_modification: now,
    };
    let (mut touched, mut seen) = (0, BTreeMap::new());
    for (path, blob) in tree {
        let full = src.join(path);
        let equal = manifest.is_some_and(|m| m.get(path) == Some(blob));
        let built_against = if equal {
            times.get(path).copied()
        } else {
            None
        };
        if let Some((sec, nsec)) = built_against {
            if stamp_of(b, &full) != Some((sec, nsec)) {
                let t = Timespec {
                    tv_sec: sec,
                    tv_nsec: nsec,
                };
                let at = Timestamps {
                    last_access: t,
                    last_modification: t,
                };
                // a file that cannot be set keeps its time: the tool then builds it again, never takes it for current
                annall::done(
                    utimensat(CWD, &full, &at, AtFlags::SYMLINK_NOFOLLOW),
                    "give a source file back the time its folder was built against",
                );
            }
        } else if !equal
            && (manifest.is_some() || has_files)
            && utimensat(CWD, &full, &touch_now, AtFlags::SYMLINK_NOFOLLOW).is_ok()
        {
            touched += 1;
        }
        if let Some(s) = stamp_of(b, &full) {
            seen.insert(path.clone(), s);
        }
    }
    let gone: Vec<&String> = manifest
        .map(|m| {
            let held: std::collections::BTreeSet<&String> = tree.iter().map(|(p, _)| p).collect();
            m.keys().filter(|p| !held.contains(p)).collect()
        })
        .unwrap_or_default();
    sync_dirs(b, src, &seen, &gone, &touch_now);
    (touched, seen)
}

/// The folders of the tree: a directory's mtime is the newest mtime of the files below it (the time its files have after
/// [`sync_mtimes`]), never the time of the checkout. A tool that watches a directory (a `rerun-if-changed` of a build script)
/// takes the newest mtime of everything in it, the directory itself included: a checkout time there would make every borrow
/// look like a change. A directory that held a file of the folder's manifest which the tree no longer has gets mtime now
/// (GONE), with each parent up to the tree root. A directory that holds no file of the tree is not touched.
fn sync_dirs(
    b: &saman::Blocking,
    src: &Path,
    seen: &BTreeMap<String, Stamp>,
    gone: &[&String],
    touch_now: &Timestamps,
) {
    let parents = |p: &str| -> Vec<String> {
        Path::new(p)
            .ancestors()
            .skip(1)
            .map(|d| d.to_string_lossy().into_owned())
            .collect()
    };
    let mut newest: BTreeMap<String, Stamp> = BTreeMap::new();
    for (path, stamp) in seen {
        for d in parents(path) {
            let e = newest.entry(d).or_insert(*stamp);
            *e = (*e).max(*stamp);
        }
    }
    let mut removed = std::collections::BTreeSet::new();
    for path in gone {
        removed.extend(parents(path));
    }
    for (dir, stamp) in &newest {
        let full = if dir.is_empty() {
            src.to_path_buf()
        } else {
            src.join(dir)
        };
        if removed.contains(dir) {
            annall::done(
                utimensat(CWD, &full, touch_now, AtFlags::SYMLINK_NOFOLLOW),
                "give a directory of the source the time a file of it was removed",
            );
        } else if stamp_of(b, &full) != Some(*stamp) {
            let t = Timespec {
                tv_sec: stamp.0,
                tv_nsec: stamp.1,
            };
            let at = Timestamps {
                last_access: t,
                last_modification: t,
            };
            annall::done(
                utimensat(CWD, &full, &at, AtFlags::SYMLINK_NOFOLLOW),
                "give a directory of the source the newest time of its files",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "now" is far past every time these tests give a file.
    const LONG_AGO: i64 = 100_000;

    /// The root of a checkout, its tree, the folder's manifest and the times it built the files against.
    type Built = (
        tempfile::TempDir,
        Vec<(String, String)>,
        BTreeMap<String, String>,
        BTreeMap<String, Stamp>,
    );

    fn set(p: &Path, secs: i64) {
        let t = Timespec {
            tv_sec: secs,
            tv_nsec: 0,
        };
        let ts = Timestamps {
            last_access: t,
            last_modification: t,
        };
        utimensat(CWD, p, &ts, AtFlags::empty()).unwrap();
    }

    fn mtime(b: &saman::Blocking, p: &Path) -> i64 {
        eitri::fs::metadata(b, p).unwrap().mtime()
    }

    /// A checkout of FILES, each file at the time the folder was built against (its time in TIMES); every directory is
    /// as new as the checkout. Returns the root, the tree, and the folder's manifest and times.
    fn checkout(b: &saman::Blocking, files: &[(&str, i64)]) -> Built {
        let root = tempfile::tempdir().unwrap();
        let (mut tree, mut manifest, mut times) = (vec![], BTreeMap::new(), BTreeMap::new());
        for (rel, secs) in files {
            let p = root.path().join(rel);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref("x")).unwrap();
            set(&p, *secs);
            tree.push(((*rel).to_string(), "blob".to_string()));
            manifest.insert((*rel).to_string(), "blob".to_string());
            times.insert((*rel).to_string(), (*secs, 0));
        }
        (root, tree, manifest, times)
    }

    fn run(
        b: &saman::Blocking,
        root: &Path,
        tree: &[(String, String)],
        manifest: &BTreeMap<String, String>,
        times: &BTreeMap<String, Stamp>,
    ) {
        sync_mtimes(b, root, tree, (Some(manifest), times), true);
    }

    #[test]
    fn a_directory_of_equal_files_gets_the_newest_of_them() {
        saman::entry(|b| {
            let (root, tree, manifest, times) =
                checkout(b, &[("src/a.rs", 1000), ("src/sub/b.rs", 2000)]);
            run(b, root.path(), &tree, &manifest, &times);
            assert_eq!(mtime(b, &root.path().join("src/sub")), 2000);
            assert_eq!(mtime(b, &root.path().join("src")), 2000);
            assert_eq!(mtime(b, root.path()), 2000, "the tree root too");
        })
        .unwrap();
    }

    #[test]
    fn a_new_file_makes_its_directory_and_every_parent_now() {
        saman::entry(|b| {
            let (root, mut tree, manifest, times) = checkout(
                b,
                &[
                    ("src/a.rs", 1000),
                    ("src/sub/b.rs", 2000),
                    ("other/c.rs", 3000),
                ],
            );
            let p = root.path().join("src/sub/new.rs");
            eitri::replace_file(b, &p, AsRef::<[u8]>::as_ref("x")).unwrap();
            tree.push(("src/sub/new.rs".into(), "blob".into()));
            run(b, root.path(), &tree, &manifest, &times);
            for d in ["src/sub", "src"] {
                assert!(mtime(b, &root.path().join(d)) > LONG_AGO, "{d}");
            }
            assert!(mtime(b, root.path()) > LONG_AGO, "the tree root");
            assert_eq!(mtime(b, &root.path().join("other")), 3000, "a sibling");
        })
        .unwrap();
    }

    #[test]
    fn a_changed_file_makes_its_directory_and_every_parent_now() {
        saman::entry(|b| {
            let (root, mut tree, manifest, times) = checkout(
                b,
                &[
                    ("src/a.rs", 1000),
                    ("src/sub/b.rs", 2000),
                    ("other/c.rs", 3000),
                ],
            );
            tree[1].1 = "other blob".into();
            run(b, root.path(), &tree, &manifest, &times);
            for d in ["src/sub", "src"] {
                assert!(mtime(b, &root.path().join(d)) > LONG_AGO, "{d}");
            }
            assert!(mtime(b, root.path()) > LONG_AGO, "the tree root");
            assert_eq!(mtime(b, &root.path().join("other")), 3000, "a sibling");
        })
        .unwrap();
    }

    #[test]
    fn a_removed_file_makes_its_directory_and_every_parent_now() {
        saman::entry(|b| {
            let (root, tree, mut manifest, mut times) = checkout(
                b,
                &[
                    ("src/a.rs", 1000),
                    ("src/sub/b.rs", 2000),
                    ("other/c.rs", 3000),
                ],
            );
            // the folder was built with src/sub/gone.rs, which this tree no longer has
            manifest.insert("src/sub/gone.rs".into(), "blob".into());
            times.insert("src/sub/gone.rs".into(), (1500, 0));
            run(b, root.path(), &tree, &manifest, &times);
            for d in ["src/sub", "src"] {
                assert!(mtime(b, &root.path().join(d)) > LONG_AGO, "{d}");
            }
            assert!(mtime(b, root.path()) > LONG_AGO, "the tree root");
            assert_eq!(mtime(b, &root.path().join("other")), 3000, "a sibling");
        })
        .unwrap();
    }

    #[test]
    fn a_directory_that_holds_no_tree_file_is_left_as_it_is() {
        saman::entry(|b| {
            let (root, tree, manifest, times) = checkout(b, &[("src/a.rs", 1000)]);
            let empty = root.path().join("src/empty");
            eitri::fs::create_dir_all(b, &empty).unwrap();
            set(&empty, 500);
            run(b, root.path(), &tree, &manifest, &times);
            assert_eq!(mtime(b, &empty), 500);
            assert_eq!(mtime(b, &root.path().join("src")), 1000);
        })
        .unwrap();
    }
}
