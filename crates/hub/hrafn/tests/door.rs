//! The per-tree git door (`TreeGit`): the `GitCli` door of user trees and the read-only `GixDoor` of touched trees
//! answer the same questions; the gix door runs no filter, hook or fsmonitor and writes nothing.
use hrafn::{Blob, GitCli, GixDoor, Head, Obj, Status, TreeChange, TreeGit};
use std::path::{Path, PathBuf};

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let o = crate::gitfx::out(b, dir, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        o.stderr_text().trim()
    );
}

fn out(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let o = crate::gitfx::out(b, dir, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        o.stderr_text().trim()
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn tmp(b: &saman::Blocking) -> tempfile::TempDir {
    tempfile::tempdir_in(eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap()).unwrap()
}

fn write(b: &saman::Blocking, root: &Path, files: &[(&str, &str)]) {
    for (p, c) in files {
        let f = root.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::replace_file(b, &f, c.as_bytes()).unwrap();
    }
}

/// Set every file's mtime back to a fixed past time, so the index written after it is not racy (file times sit on 1 ms ticks).
fn backdate(b: &saman::Blocking, root: &Path, paths: &[&str]) {
    let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for p in paths {
        let f = eitri::open_lock(b, &root.join(p), 0o600).unwrap();
        f.set_modified(then).unwrap();
    }
}

fn init(b: &saman::Blocking, root: &Path) {
    git(b, root, &["init", "-q", "-b", "main"]);
}

fn commit(b: &saman::Blocking, root: &Path, msg: &str) -> String {
    git(b, root, &["add", "-A"]);
    git(b, root, &["commit", "-q", "--allow-empty", "-m", msg]);
    out(b, root, &["rev-parse", "HEAD"])
}

fn doors() -> Vec<(&'static str, Box<dyn TreeGit>)> {
    vec![("cli", Box::new(GitCli)), ("gix", Box::new(GixDoor))]
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn head_reads_symref_and_detached() {
    saman::entry(|b| {
        for (name, d) in doors() {
            let t = tmp(b);
            let r = t.path();
            init(b, r);
            assert_eq!(
                d.head(b, r).unwrap(),
                Head {
                    id: None,
                    symref: Some("refs/heads/main".into())
                },
                "{name}: unborn"
            );
            write(b, r, &[("a.txt", "a\n")]);
            let c = commit(b, r, "one");
            assert_eq!(
                d.head(b, r).unwrap(),
                Head {
                    id: Some(c.clone()),
                    symref: Some("refs/heads/main".into())
                },
                "{name}: on a branch"
            );
            git(b, r, &["checkout", "-q", "--detach"]);
            assert_eq!(
                d.head(b, r).unwrap(),
                Head {
                    id: Some(c),
                    symref: None
                },
                "{name}: detached"
            );
        }
    })
    .unwrap();
}

/// A gitlink of a commit that is not in the repository (a submodule entry without its clone).
fn add_gitlink(b: &saman::Blocking, r: &Path, path: &str) {
    let sha = "1111111111111111111111111111111111111111";
    git(
        b,
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},{path}"),
        ],
    );
}

#[test]
fn ls_tree_lists_blobs_and_skips_gitlinks() {
    saman::entry(|b| {
        for (name, d) in doors() {
            let t = tmp(b);
            let r = t.path();
            init(b, r);
            write(b, r, &[("a.txt", "a\n"), ("d/e/b.rs", "fn b() {}\n")]);
            eitri::fs::symlink(b, "a.txt", r.join("ln")).unwrap();
            git(b, r, &["add", "-A"]);
            add_gitlink(b, r, "sub");
            git(b, r, &["commit", "-q", "-m", "one"]);
            let c = out(b, r, &["rev-parse", "HEAD"]);
            let got = d.ls_tree(b, r, &c).unwrap();
            let want: Vec<(String, u32, String)> = ["a.txt", "d/e/b.rs", "ln"]
                .iter()
                .map(|p| {
                    let mode = if *p == "ln" { 0o120000 } else { 0o100644 };
                    (
                        p.to_string(),
                        mode,
                        out(b, r, &["rev-parse", &format!("HEAD:{p}")]),
                    )
                })
                .collect();
            let got: Vec<(String, u32, String)> =
                got.into_iter().map(|e| (e.path, e.mode, e.blob)).collect();
            assert_eq!(got, want, "{name}");
        }
    })
    .unwrap();
}

#[test]
fn gitlinks_and_renames_handled() {
    saman::entry(|b| {
        for (name, d) in doors() {
            let t = tmp(b);
            let r = t.path();
            init(b, r);
            write(
                b,
                r,
                &[
                    ("a.txt", "same\n"),
                    ("d/b.txt", "one\n"),
                    ("k.txt", "keep\n"),
                ],
            );
            let c1 = commit(b, r, "one");
            let a = out(b, r, &["rev-parse", "HEAD:a.txt"]);
            let b1 = out(b, r, &["rev-parse", "HEAD:d/b.txt"]);
            git(b, r, &["mv", "a.txt", "c.txt"]);
            write(b, r, &[("d/b.txt", "two\n")]);
            git(b, r, &["add", "-A"]);
            add_gitlink(b, r, "sub");
            git(b, r, &["commit", "-q", "-m", "two"]);
            let c2 = out(b, r, &["rev-parse", "HEAD"]);
            let b2 = out(b, r, &["rev-parse", "HEAD:d/b.txt"]);
            let f = |blob: &str| {
                Some(Obj {
                    mode: 0o100644,
                    blob: blob.to_string(),
                })
            };
            assert_eq!(
                d.tree_diff(b, r, &c1, &c2).unwrap(),
                vec![
                    TreeChange {
                        path: "a.txt".into(),
                        old: f(&a),
                        new: None
                    },
                    TreeChange {
                        path: "c.txt".into(),
                        old: None,
                        new: f(&a)
                    },
                    TreeChange {
                        path: "d/b.txt".into(),
                        old: f(&b1),
                        new: f(&b2)
                    },
                ],
                "{name}: a rename is a deletion and an addition; the gitlink gives nothing"
            );
            assert_eq!(
                d.tree_diff(b, r, &c2, &c2).unwrap(),
                vec![],
                "{name}: same commit"
            );
        }
    })
    .unwrap();
}

#[test]
fn stat_status_reports_dirty_and_untracked() {
    saman::entry(|b| {
        for (name, d) in doors() {
            let t = tmp(b);
            let r = t.path();
            init(b, r);
            let files = ["a.txt", "b.txt", "c.txt", "e.txt", ".gitignore"];
            write(
                b,
                r,
                &[
                    ("a.txt", "a\n"),
                    ("b.txt", "b\n"),
                    ("c.txt", "c\n"),
                    ("e.txt", "e\n"),
                    (".gitignore", "*.log\n"),
                ],
            );
            backdate(b, r, &files);
            commit(b, r, "one");
            write(
                b,
                r,
                &[
                    ("a.txt", "a changed\n"),
                    ("u.txt", "u\n"),
                    ("i.log", "i\n"),
                    ("n/x.txt", "x\n"),
                ],
            );
            eitri::fs::remove_file(b, r.join("b.txt")).unwrap();
            write(b, r, &[("c.txt", "c staged\n")]);
            git(b, r, &["add", "c.txt"]);
            backdate(b, r, &["c.txt"]);
            // `c.txt` is staged with a backdated stat: only index-against-HEAD finds it; a re-add keeps the index stat right
            git(b, r, &["add", "c.txt"]);
            eitri::fs::create_dir(b, r.join("inner")).unwrap();
            init(b, &r.join("inner"));
            write(b, r, &[("inner/z.txt", "z\n")]);
            assert_eq!(
                d.stat_status(b, r).unwrap(),
                Status {
                    dirty: s(&["a.txt", "b.txt", "c.txt"]),
                    untracked: s(&["n/x.txt", "u.txt"])
                },
                "{name}"
            );
        }
    })
    .unwrap();
}

/// `.gitattributes` naming each conversion, and paths that have none.
const ATTRS: &str = "a.txt filter=mark\nb.txt text\nc.txt eol=crlf\nd.txt ident\ne.txt -text\n\
                     g.txt working-tree-encoding=UTF-16\nh.txt text=auto\n*.rs linguist-generated\n";

#[test]
fn filtered_names_conversion_attributes() {
    saman::entry(|b| {
        for (name, d) in doors() {
            let t = tmp(b);
            let r = t.path();
            init(b, r);
            write(b, r, &[(".gitattributes", ATTRS)]);
            let all = s(&[
                "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "x.rs",
            ]);
            assert_eq!(
                d.filtered(b, r, &all).unwrap(),
                s(&["a.txt", "b.txt", "c.txt", "d.txt", "g.txt", "h.txt"]),
                "{name}"
            );
        }
    })
    .unwrap();
}

/// A marker script: appends its name to `marker` and passes stdin through (a clean or smudge filter must answer).
fn marker_script(b: &saman::Blocking, dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let p = dir.join(name);
    hlaup::write(
        b,
        &p,
        format!("#!/bin/sh\necho {name} >> '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    p
}

fn git_dir_snapshot(b: &saman::Blocking, r: &Path) -> Vec<(PathBuf, std::time::SystemTime, u64)> {
    let mut v = Vec::new();
    let mut stack = vec![r.join(".git")];
    while let Some(d) = stack.pop() {
        for e in eitri::fs::read_dir(b, &d).unwrap() {
            let e = e.unwrap();
            let m = e.metadata().unwrap();
            if m.is_dir() {
                stack.push(e.path());
            } else {
                v.push((e.path(), m.modified().unwrap(), m.len()));
            }
        }
    }
    v.sort();
    v
}

#[test]
fn gix_door_runs_no_filters_or_hooks() {
    saman::entry(|b| {
        let t = tmp(b);
        let r = t.path().join("repo");
        let bin = t.path().join("bin");
        eitri::fs::create_dir_all(b, &r).unwrap();
        eitri::fs::create_dir_all(b, &bin).unwrap();
        let marker = t.path().join("marker");
        let r = r.as_path();
        init(b, r);
        write(
            b,
            r,
            &[
                (".gitattributes", "*.txt filter=mark\n"),
                ("f.txt", "x\n"),
                ("p.rs", "fn p() {}\n"),
            ],
        );
        commit(b, r, "one");
        let clean = marker_script(b, &bin, "clean", &marker);
        let smudge = marker_script(b, &bin, "smudge", &marker);
        let process = marker_script(b, &bin, "process", &marker);
        let fsmonitor = marker_script(b, &bin, "fsmonitor", &marker);
        for (k, v) in [
            ("filter.mark.clean", &clean),
            ("filter.mark.smudge", &smudge),
            ("filter.mark.process", &process),
            ("core.fsmonitor", &fsmonitor),
        ] {
            git(b, r, &["config", k, v.to_str().unwrap()]);
        }
        git(b, r, &["config", "filter.mark.required", "true"]);
        for hook in [
            "pre-commit",
            "post-checkout",
            "post-index-change",
            "reference-transaction",
            "pre-auto-gc",
            "fsmonitor-watchman",
        ] {
            marker_script(b, &r.join(".git/hooks"), hook, &marker);
        }
        // a dirty, a new and a racy file, so a status or a refresh would have to read and filter them
        write(b, r, &[("f.txt", "x dirty\n"), ("n.txt", "new\n")]);
        match eitri::fs::remove_file(b, &marker) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => panic!("the marker: {e}"),
        }
        let before = git_dir_snapshot(b, r);
        let index_before = eitri::fs::read(b, r.join(".git/index")).unwrap();

        let d = GixDoor;
        let head = d.head(b, r).unwrap();
        let c = head.id.clone().unwrap();
        d.ls_tree(b, r, &c).unwrap();
        d.tree_diff(b, r, &c, &c).unwrap();
        let st = d.stat_status(b, r).unwrap();
        assert!(st.dirty.contains(&"f.txt".to_string()), "{st:?}");
        let paths = s(&["f.txt", "n.txt", "p.rs"]);
        let blobs = d.blobs(b, r, &paths).unwrap();
        d.filtered(b, r, &paths).unwrap();
        let g = d.as_git();
        g.ls_files(b, r).unwrap();
        g.blobs(b, r, &paths).unwrap();
        g.nested(b, r).unwrap();
        g.generated(b, r, &paths).unwrap();
        g.head(b, r).unwrap();

        assert!(
            !eitri::fs::present(b, &marker),
            "ran: {}",
            eitri::read_string(b, &marker, 4 << 20).unwrap_or_default()
        );
        assert_eq!(git_dir_snapshot(b, r), before, "the gitdir is unchanged");
        assert_eq!(
            eitri::fs::read(b, r.join(".git/index")).unwrap(),
            index_before
        );
        assert!(
            blobs[0].uncertain && blobs[1].uncertain,
            "filtered paths are uncertain: {blobs:?}"
        );
        assert!(!blobs[2].uncertain, "{blobs:?}");

        // the marker works: git itself runs the filter on the same file (and fails: the marker is no filter protocol)
        drop(crate::gitfx::out(b, r, &["hash-object", "f.txt"]));
        assert!(
            eitri::fs::present(b, &marker),
            "the clean filter writes the marker when git runs it"
        );
    })
    .unwrap();
}

#[test]
fn raw_hash_equals_hash_object_no_filters() {
    saman::entry(|b2| {
        let t = tmp(b2);
        let r = t.path();
        init(b2, r);
        git(b2, r, &["config", "filter.up.clean", "tr a-z A-Z"]);
        git(b2, r, &["config", "core.autocrlf", "false"]);
        write(
            b2,
            r,
            &[
                (
                    ".gitattributes",
                    "f.txt filter=up\nc.txt text eol=crlf\nk.txt ident\n",
                ),
                ("f.txt", "lower\n"),
                ("c.txt", "one\r\ntwo\r\n"),
                ("k.txt", "$Id$\n"),
                ("p.rs", "fn p() {}\n"),
            ],
        );
        eitri::fs::symlink(b2, "p.rs", r.join("ln")).unwrap();
        let paths = s(&["f.txt", "c.txt", "k.txt", "p.rs", "ln"]);
        let got = GixDoor.blobs(b2, r, &paths).unwrap();
        for (p, b) in paths.iter().zip(&got) {
            let want = if p == "ln" {
                // a link's blob is its target, as git stores it
                let o = crate::gitfx::out_with(
                    b2,
                    r,
                    &["hash-object", "--no-filters", "--stdin"],
                    &[],
                    b"p.rs".to_vec(),
                );
                String::from_utf8_lossy(&o.stdout).trim().to_string()
            } else {
                out(b2, r, &["hash-object", "--no-filters", p])
            };
            assert_eq!(b.id, want, "{p}");
        }
        assert_eq!(
            got.iter().map(|b| b.uncertain).collect::<Vec<_>>(),
            [true, true, true, false, false],
            "{got:?}"
        );
        // the cli door hashes with filters, as the base does; its blobs are never uncertain
        let cli: Vec<Blob> = GitCli.blobs(b2, r, &s(&["f.txt", "p.rs"])).unwrap();
        assert_eq!(cli[0].id, out(b2, r, &["hash-object", "f.txt"]));
        assert_ne!(cli[0].id, got[0].id, "the filter changes the cli blob");
        assert!(cli.iter().all(|b| !b.uncertain));
    })
    .unwrap();
}
