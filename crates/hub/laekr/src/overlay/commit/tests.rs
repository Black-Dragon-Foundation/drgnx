//! `tx commit`: the files written are the files `check` saw, a changed disk or a stale token writes nothing, a write that
//! does not read back is an error, and a message makes one git commit of those files with the repository's hooks.
//!
//! test-pattern: real disk (D). Temporary folders and a real git; the one fault is a disk that loses bytes.

use super::*;
use spor::overlay::{ABSENT, overlay_hash, text_hash};
use std::path::PathBuf;

/// A folder with the files FILES (path and text).
fn folder(b: &saman::Blocking, files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    for (p, t) in files {
        put(b, &root, p, t);
    }
    (d, root)
}

fn put(b: &saman::Blocking, root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, text.as_bytes()).unwrap();
}

fn text(b: &saman::Blocking, root: &Path, rel: &str) -> Option<String> {
    eitri::fs::read_to_string(b, root.join(rel)).ok()
}

/// The overlay of the tests: `a.rs` changed, `b.rs` deleted, `c.rs` new; its base and its texts.
fn overlay() -> (BTreeMap<String, Option<String>>, BTreeMap<String, String>) {
    let texts = BTreeMap::from([
        ("a.rs".to_owned(), Some("fn a2() {}\n".to_owned())),
        ("b.rs".to_owned(), None),
        ("c.rs".to_owned(), Some("fn c() {}\n".to_owned())),
    ]);
    let base = BTreeMap::from([
        ("a.rs".to_owned(), text_hash("fn a() {}\n")),
        ("b.rs".to_owned(), text_hash("fn b() {}\n")),
        ("c.rs".to_owned(), ABSENT.to_owned()),
    ]);
    (texts, base)
}

fn on_disk(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf) {
    folder(b, &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")])
}

#[test]
fn a_commit_writes_exactly_what_check_saw() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let w = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        )
        .unwrap();
        assert_eq!(w.files, ["a.rs", "b.rs", "c.rs"]);
        // the bytes on the disk are the overlay's texts at the token
        assert_eq!(text(b, &root, "a.rs").as_deref(), Some("fn a2() {}\n"));
        assert_eq!(text(b, &root, "b.rs"), None, "a deleted file is gone");
        assert_eq!(text(b, &root, "c.rs").as_deref(), Some("fn c() {}\n"));
    })
    .unwrap();
}

#[test]
fn a_stale_token_is_refused() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        // `check` saw other texts than the overlay has now
        let mut seen = texts.clone();
        seen.insert("a.rs".to_owned(), Some("fn a1() {}\n".to_owned()));
        let token = overlay_hash(&seen);
        let r = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        );
        assert_eq!(r, Err(Refusal::StaleToken));
        assert_eq!(text(b, &root, "a.rs").as_deref(), Some("fn a() {}\n"));
        assert_eq!(text(b, &root, "c.rs"), None);
    })
    .unwrap();
}

/// The user's editor saves `a.rs` between `check` and `commit`: the commit refuses, names the file, and writes not even the
/// files that did not change on the disk.
#[test]
fn a_disk_change_after_check_refuses_the_whole_commit_and_keeps_the_overlay() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        put(b, &root, "a.rs", "fn a_by_the_user() {}\n");
        let r = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        );
        assert_eq!(
            r,
            Err(Refusal::DiskDiffers {
                files: vec!["a.rs".to_owned()]
            })
        );
        assert_eq!(
            text(b, &root, "a.rs").as_deref(),
            Some("fn a_by_the_user() {}\n"),
            "the user's text stays"
        );
        assert_eq!(
            text(b, &root, "b.rs").as_deref(),
            Some("fn b() {}\n"),
            "no other file is written or removed"
        );
        assert_eq!(text(b, &root, "c.rs"), None);
        // a new file that appeared on the disk is a difference too
        put(b, &root, "a.rs", "fn a() {}\n");
        put(b, &root, "c.rs", "fn c_by_the_user() {}\n");
        let r = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        );
        assert_eq!(
            r,
            Err(Refusal::DiskDiffers {
                files: vec!["c.rs".to_owned()]
            })
        );
    })
    .unwrap();
}

/// A disk that keeps half of the bytes it was given: the write says it went well and the read-back says it did not.
struct Torn;

impl Files for Torn {
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
        Disk.read(b, root, path)
    }

    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        expected: Option<eitri::safe::Id>,
        bytes: Option<&[u8]>,
    ) -> villa::Result<Vec<PathBuf>> {
        Disk.write(b, root, path, expected, bytes.map(|x| &x[..x.len() / 2]))
    }
}

#[test]
fn a_write_that_does_not_read_back_is_an_error_never_success() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let r = write_all(
            b,
            &Torn,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        );
        match r {
            Err(Refusal::NotWritten { files, .. }) => assert_eq!(files, ["a.rs", "c.rs"]),
            other => panic!("a torn write was not an error: {other:?}"),
        }
    })
    .unwrap();
}

/// A disk on which the write of one file fails; or on which, as `a.rs` is written, the user saves another.
struct Faulty {
    fails: &'static str,
    user_saves: Option<&'static str>,
}

impl Files for Faulty {
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>> {
        Disk.read(b, root, path)
    }

    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        expected: Option<eitri::safe::Id>,
        bytes: Option<&[u8]>,
    ) -> villa::Result<Vec<PathBuf>> {
        if let Some(other) = self.user_saves
            && path == "a.rs"
        {
            put(b, root, other, "fn by_the_user() {}\n");
        }
        if path == self.fails {
            return Err(villa::Error::invalid("the disk refused the write"));
        }
        Disk.write(b, root, path, expected, bytes)
    }
}

/// The same file saved by the user as its write runs: the user's text stays, and the answer names the file and why.
#[test]
fn a_file_saved_as_it_is_written_keeps_the_users_text() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let refused = write_all(
            b,
            &Faulty {
                fails: "",
                user_saves: Some("a.rs"),
            },
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        )
        .expect_err("the user's text is there");
        assert_eq!(
            eitri::read_file(b, &root.join("a.rs"), 1 << 20).unwrap(),
            b"fn by_the_user() {}\n"
        );
        let said = refused.to_string();
        assert!(
            said.contains("a.rs") && said.contains("another text"),
            "{said}"
        );
    })
    .unwrap();
}

/// Some files written and one not: the answer names both lists, and the next commit of the same overlay writes the rest.
#[test]
fn a_commit_that_failed_in_part_names_both_lists_and_can_be_made_again() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let req = Request {
            root: &root,
            token: &token,
            texts: &texts,
            base: &base,
            unsaved: &[],
            unplaced: &[],
            unknown: &[],
        };
        let faulty = Faulty {
            fails: "c.rs",
            user_saves: None,
        };
        let why = write_all(b, &faulty, &req).unwrap_err().to_string();
        assert!(why.contains("not written: c.rs"), "{why}");
        assert!(why.contains("a.rs, b.rs"), "{why}");
        // the two that were written are the overlay's own text: no difference of the disk
        let again = write_all(b, &Disk, &req);
        assert!(again.is_ok(), "{again:?}");
        assert_eq!(text(b, &root, "c.rs").as_deref(), Some("fn c() {}\n"));
    })
    .unwrap();
}

/// The user saves a file after the commit compared the files and before its own write: the user's text stays.
#[test]
fn a_save_between_the_compare_and_the_write_is_not_lost() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let faulty = Faulty {
            fails: "",
            user_saves: Some("c.rs"),
        };
        let r = write_all(
            b,
            &faulty,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        );
        assert_eq!(
            text(b, &root, "c.rs").as_deref(),
            Some("fn by_the_user() {}\n")
        );
        let why = r.unwrap_err().to_string();
        assert!(why.contains("not written: c.rs"), "{why}");
    })
    .unwrap();
}

/// Run the shell SCRIPT in DIR, panicking on failure.
fn sh(b: &saman::Blocking, dir: &Path, script: &str) -> String {
    let out = crate::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A message makes one git commit of the written files and no other, and the repository's `pre-commit` hook runs.
#[test]
fn a_commit_with_a_message_makes_one_git_commit_of_those_files_with_the_hooks() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        sh(
            b,
            &root,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
             && git config commit.gpgsign false && printf 'other\\n' > other.txt \
             && git add . && git commit -q -m init \
             && printf '#!/bin/sh\\necho ran > .git/hook-ran\\n' > .git/hooks/pre-commit \
             && chmod +x .git/hooks/pre-commit",
        );
        // an unrelated change that the user has staged stays out of the commit
        sh(
            b,
            &root,
            "printf 'edited\\n' >> other.txt && git add other.txt",
        );
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let w = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &[],
                unknown: &[],
            },
        )
        .unwrap();
        let id = git_commit(b, &root, &w.files, "change by handle", &no_login_env(b))
            .unwrap()
            .unwrap();
        assert_eq!(sh(b, &root, "git rev-parse HEAD").trim(), id);
        let shown = sh(b, &root, "git show --name-status --format=%s HEAD");
        assert_eq!(
            shown.lines().collect::<Vec<_>>(),
            ["change by handle", "", "M\ta.rs", "D\tb.rs", "A\tc.rs"],
            "{shown}"
        );
        assert!(
            eitri::fs::present(b, root.join(".git/hook-ran")),
            "the hook ran"
        );
        assert_eq!(
            sh(b, &root, "git status --porcelain").trim(),
            "M  other.txt",
            "the user's staged file is still staged"
        );
        assert_eq!(sh(b, &root, "git rev-list --count HEAD").trim(), "2");
    })
    .unwrap();
}

/// Catches: a name with `[` that git reads as a pattern, so the user's change of another file goes into the commit.
#[test]
fn a_commit_of_a_name_with_pattern_letters_takes_only_that_file() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        sh(
            b,
            &root,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
             && git config commit.gpgsign false && printf 'o\\n' > '[id].tsx' && printf 'o\\n' > d.tsx \
             && git add . && git commit -q -m init && printf 'n\\n' > '[id].tsx' && printf 'n\\n' > d.tsx",
        );
        let paths = ["[id].tsx".to_owned()];
        git_commit(b, &root, &paths, "one", &no_login_env(b)).unwrap();
        let shown = sh(b, &root, "git show --name-only --format= HEAD");
        assert_eq!(shown.trim(), "[id].tsx");
    })
    .unwrap();
}

/// The commit is made and its id cannot be read: that is not "no commit".
#[test]
fn a_git_commit_whose_id_cannot_be_read_is_still_made() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        sh(
            b,
            &root,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
             && git config commit.gpgsign false && git add . && git commit -q -m init \
             && printf '#!/bin/sh\\nmv .git/HEAD .git/HEAD.kept\\n' > .git/hooks/post-commit \
             && chmod +x .git/hooks/post-commit",
        );
        put(b, &root, "a.rs", "fn a2() {}\n");
        let id = git_commit(b, &root, &["a.rs".to_owned()], "change", &no_login_env(b)).unwrap();
        assert_eq!(id, None);
        let log = sh(
            b,
            &root,
            "mv .git/HEAD.kept .git/HEAD && git log -1 --format=%s",
        );
        assert_eq!(log.trim(), "change");
    })
    .unwrap();
}

/// The editor's text of a file that the commit would write, and that is not the disk's: nothing is written. The editor's
/// text of a file as the disk has it stops nothing.
#[test]
fn unsaved_text_of_a_changed_file_refuses_the_whole_commit() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let held = |text: &str| vec![("a.rs".to_owned(), std::sync::Arc::from(text.as_bytes()))];
        let commit = |unsaved: &[(String, std::sync::Arc<[u8]>)]| {
            write_all(
                b,
                &Disk,
                &Request {
                    root: &root,
                    token: &token,
                    texts: &texts,
                    base: &base,
                    unsaved,
                    unplaced: &[],
                    unknown: &[],
                },
            )
        };
        assert_eq!(
            commit(&held("fn typed() {}\n")),
            Err(Refusal::Unsaved {
                files: vec!["a.rs".to_owned()]
            })
        );
        assert_eq!(text(b, &root, "a.rs").as_deref(), Some("fn a() {}\n"));
        assert_eq!(text(b, &root, "c.rs"), None, "no file is written");
        assert!(commit(&held("fn a() {}\n")).is_ok());
    })
    .unwrap();
}

/// The editor holds unsaved text of a document that the trunk gives no path, and its journal id is the one of a file that
/// the commit writes: that file's text would be lost, so the commit writes nothing.
#[test]
fn unsaved_text_without_a_path_refuses_a_commit_of_its_file() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let unplaced = [skra::doc_id_of(&root.join("a.rs")).0];
        let r = write_all(
            b,
            &Disk,
            &Request {
                root: &root,
                token: &token,
                texts: &texts,
                base: &base,
                unsaved: &[],
                unplaced: &unplaced,
                unknown: &[],
            },
        );
        assert_eq!(
            r,
            Err(Refusal::Unsaved {
                files: vec!["a.rs".to_owned()]
            })
        );
        assert_eq!(text(b, &root, "a.rs").as_deref(), Some("fn a() {}\n"));
    })
    .unwrap();
}

/// The hub does not know the editor's text of a file: a commit that writes that file is refused and says why; a commit
/// that does not write it goes on.
#[test]
fn a_file_whose_editor_text_is_not_known_refuses_only_a_commit_that_writes_it() {
    saman::entry(|b| {
        let (_d, root) = on_disk(b);
        let (texts, base) = overlay();
        let token = overlay_hash(&texts);
        let mut req = Request {
            root: &root,
            token: &token,
            texts: &texts,
            base: &base,
            unsaved: &[],
            unplaced: &[],
            unknown: &[],
        };
        let mine = [("a.rs".to_owned(), "it changed outside".into())];
        req.unknown = &mine;
        assert_eq!(
            write_all(b, &Disk, &req),
            Err(Refusal::NotKnown {
                files: vec!["a.rs: it changed outside".to_owned()]
            })
        );
        assert_eq!(text(b, &root, "a.rs").as_deref(), Some("fn a() {}\n"));
        let other = [("z.rs".to_owned(), "it changed outside".into())];
        req.unknown = &other;
        assert!(write_all(b, &Disk, &req).is_ok());
    })
    .unwrap();
}

/// The user's environment with no login shell to read: git runs with the test's own.
fn no_login_env(b: &saman::Blocking) -> stofn::user_env::UserEnv {
    let shell = stofn::shell_env::ShellEnv::default();
    shell.replace(vec![("SHELL".to_owned(), "/nonexistent/sh".to_owned())]);
    stofn::user_env::UserEnv::read(b, &shell, Path::new("/"), None)
}
