//! The ranked file query: the name list a root gives (a repository's `git ls-files`, a walk elsewhere) and the ranking
//! of a query over it.

use hrafn::files::Caller;
use hrafn::rank::{NameList, names};
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn write(b: &saman::Blocking, root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, bytes).unwrap();
}

fn repo(b: &saman::Blocking) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let ok = crate::gitfx::out(b, d.path(), &["init", "-q"])
        .status
        .success();
    assert!(ok, "git init");
    d
}

fn top(list: &NameList, query: &str, n: usize) -> Vec<String> {
    list.top(query, n, &AtomicBool::new(false))
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .collect()
}

fn list(paths: &[&str]) -> NameList {
    NameList::new(paths.iter().map(|p| p.to_string()).collect())
}

/// Pattern D. A basename that starts with the query first, then one that holds it, then a path that holds it; the
/// words of a query must all be there; a row's runs are where the words matched.
#[test]
fn ranks_basename_prefix_first() {
    let l = list(&["map/a.rs", "z/roadmap.rs", "src/map.rs", "src/xmap.rs"]);
    assert_eq!(
        top(&l, "map", 10),
        ["src/map.rs", "src/xmap.rs", "z/roadmap.rs", "map/a.rs"]
    );
    assert_eq!(top(&l, "MAP src", 10), ["src/map.rs", "src/xmap.rs"]);
    let r = l.top("map", 1, &AtomicBool::new(false)).unwrap();
    assert_eq!(r[0].runs, [(4, 7)]);
    let r = l.top("rs src", 1, &AtomicBool::new(false)).unwrap();
    assert_eq!(r[0].runs, [(0, 3), (8, 10)]);
}

/// Pattern D. By name (the Explorer's Find) only the basenames hold the words: a path that holds them elsewhere is
/// left out, the order is the same.
#[test]
fn by_name_only_the_basenames_count() {
    let l = list(&["map/a.rs", "z/roadmap.rs", "src/map.rs", "src/xmap.rs"]);
    let got: Vec<String> = l
        .top_names("map", 10, &AtomicBool::new(false))
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(got, ["src/map.rs", "src/xmap.rs", "z/roadmap.rs"]);
    let r = l.top_names("rs src", 10, &AtomicBool::new(false)).unwrap();
    assert!(r.is_empty());
}

/// Pattern D. In a repository the list is git's: `.gitignore` leaves files out, and the exclude globs do too.
#[test]
fn respects_ignore_rules() {
    saman::entry(|b| {
        let d = repo(b);
        write(b, d.path(), ".gitignore", b"build/\n*.log\n");
        for f in ["a.rs", "build/out.rs", "x.log", "vendor/v.rs"] {
            write(b, d.path(), f, b"x\n");
        }
        let got = names(b, d.path(), false, Caller::Agent, &["vendor/**".into()]).unwrap();
        assert_eq!(got, ["a.rs"]);
    })
    .unwrap();
}

/// Pattern D. Nothing is read: a binary file and one over the index's size limit are names like any other.
#[test]
fn lists_binary_and_large_files() {
    saman::entry(|b| {
        let d = repo(b);
        write(b, d.path(), "bin.dat", b"\0\x01\x02\0");
        write(
            b,
            d.path(),
            "big.txt",
            &vec![b'a'; 2 * hrafn::files::MAX_FILE_BYTES as usize],
        );
        assert_eq!(
            names(b, d.path(), false, Caller::Agent, &[]).unwrap(),
            ["big.txt", "bin.dat"]
        );
    })
    .unwrap();
}

/// Pattern D. A link is a name: to a file or to a folder, it is listed and never followed.
#[test]
fn lists_links_without_following() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        write(b, d.path(), "d/f.rs", b"x\n");
        eitri::fs::symlink(b, d.path().join("d"), d.path().join("ld")).unwrap();
        eitri::fs::symlink(b, d.path().join("d/f.rs"), d.path().join("lf")).unwrap();
        eitri::fs::symlink(b, "/", d.path().join("root")).unwrap();
        assert_eq!(
            names(b, d.path(), false, Caller::Agent, &[]).unwrap(),
            ["d/f.rs", "ld", "lf", "root"]
        );
    })
    .unwrap();
}

/// Pattern D. Outside a repository the walk applies every `.gitignore` it meets (a deeper file's rules first, the last
/// matching line of a file wins, `!` keeps), and skips `.git` folders.
#[test]
fn non_git_root_lists_files() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        write(
            b,
            d.path(),
            ".gitignore",
            b"# built\ntarget/\n*.log\n!keep.log\n/top.rs\n",
        );
        write(b, d.path(), "sub/.gitignore", b"gen.rs\n!x.log\n");
        for f in [
            "a.rs",
            "gen.rs",
            "keep.log",
            "x.log",
            "top.rs",
            "target/t.rs",
            "sub/b.rs",
            "sub/gen.rs",
            "sub/top.rs",
            "sub/x.log",
            "inner/.git/HEAD",
            "inner/c.rs",
        ] {
            write(b, d.path(), f, b"x\n");
        }
        assert_eq!(
            names(b, d.path(), false, Caller::Agent, &[]).unwrap(),
            [
                "a.rs",
                "gen.rs",
                "inner/c.rs",
                "keep.log",
                "sub/b.rs",
                "sub/top.rs",
                "sub/x.log"
            ]
        );
    })
    .unwrap();
}

/// Pattern D. Only the N best come back, and the shortest win among equals.
#[test]
fn top_n_only() {
    let paths: Vec<String> = (0..100).map(|i| format!("f{i}.rs")).collect();
    let l = NameList::new(paths);
    assert_eq!(
        top(&l, "f", 5),
        ["f0.rs", "f1.rs", "f2.rs", "f3.rs", "f4.rs"]
    );
}

/// Pattern D. A query whose cancel flag a newer one set gives nothing.
#[test]
fn cancels_stale_query() {
    let l = NameList::new((0..10_000).map(|i| format!("f{i}.rs")).collect());
    assert!(l.top("f", 5, &AtomicBool::new(true)).is_none());
    assert!(l.top("f", 5, &AtomicBool::new(false)).is_some());
}

fn dotted(b: &saman::Blocking) -> tempfile::TempDir {
    let d = repo(b);
    for f in [".github/ci.yml", ".env", "id_rsa.pem", "a.rs"] {
        write(b, d.path(), f, b"x\n");
    }
    d
}

/// Pattern D. The user's query with ignored files included: dot paths and secret-looking names are listed.
#[test]
fn search_setting_real_lists_dot_paths() {
    saman::entry(|b| {
        let d = dotted(b);
        assert_eq!(
            names(b, d.path(), true, Caller::User, &[]).unwrap(),
            [".env", ".github/ci.yml", "a.rs", "id_rsa.pem"]
        );
    })
    .unwrap();
}

/// Pattern D. Without ignored files (the default): the one admission leaves them out.
#[test]
fn search_setting_index_hides_them() {
    saman::entry(|b| {
        let d = dotted(b);
        assert_eq!(
            names(b, d.path(), false, Caller::Agent, &[]).unwrap(),
            ["a.rs"]
        );
    })
    .unwrap();
}

/// Pattern D. A `.gitignore` that is a link is not read: the walk never follows a link out of the tree for rules.
#[test]
fn a_gitignore_that_is_a_link_is_not_read() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        write(b, d.path(), "rules.txt", b"linked.rs\n");
        eitri::fs::symlink(b, "rules.txt", d.path().join(".gitignore")).unwrap();
        write(b, d.path(), "linked.rs", b"x\n");
        write(b, d.path(), "a.rs", b"x\n");
        assert_eq!(
            names(b, d.path(), false, Caller::Agent, &[]).unwrap(),
            ["a.rs", "linked.rs", "rules.txt"]
        );
    })
    .unwrap();
}
