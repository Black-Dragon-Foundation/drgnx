//! test-pattern: real process (D): git makes the repository; the reads after it start none.

use super::*;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

#[test]
fn a_worktree_among_many_is_known_with_no_git_process() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let main = dir.join("main");
        eitri::fs::create_dir_all(b, main.join("src")).unwrap();
        git(b, &main, &["init", "-q"]);
        git(b, &main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        for i in 0..30 {
            let at = format!("../w{i}");
            git(
                b,
                &main,
                &["worktree", "add", "-q", "--detach", at.as_str()],
            );
        }
        let before = draugr::spawn::started();
        let common = main.join(".git");
        let linked = dir.join("w7");
        let want = |top: &Path| Place {
            top: top.to_path_buf(),
            main: main.clone(),
            common: common.clone(),
        };
        assert_eq!(place(b, &main.join("src")), Some(want(&main)));
        // a file that is not there yet, in folders that are not there yet
        assert_eq!(place(b, &linked.join("new/file.rs")), Some(want(&linked)));
        // nothing of git's own folder is in a checkout
        assert_eq!(place(b, &main.join(".git/config")), None);
        // a pointer that the repository does not point back to is no worktree of it
        let forged = dir.join("forged");
        eitri::fs::create_dir_all(b, &forged).unwrap();
        let pointer = format!("gitdir: {}\n", common.join("worktrees/w7").display());
        eitri::fs::write(b, forged.join(".git"), pointer).unwrap();
        assert_eq!(place(b, &forged), None);
        assert_eq!(draugr::spawn::started(), before, "no process is started");
    })
    .unwrap();
}

/// Where git says something that the files do not show, the checkout is not known: the hook then allows.
#[test]
fn a_linked_git_folder_and_a_redirected_tree_are_not_known() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let repo = |name: &str| {
            let at = dir.join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            git(b, &at, &["init", "-q"]);
            at
        };
        // `.git` is a symlink to a git folder elsewhere
        let linked = repo("linked");
        eitri::fs::rename(b, linked.join(".git"), dir.join("kept")).unwrap();
        eitri::fs::symlink(b, dir.join("kept"), linked.join(".git")).unwrap();
        assert_eq!(place(b, &linked.join("a.rs")), None);
        // `core.worktree` names another tree than the folder that holds `.git`
        let moved = repo("moved");
        eitri::fs::create_dir_all(b, dir.join("tree")).unwrap();
        let tree = dir.join("tree").display().to_string();
        git(b, &moved, &["config", "core.worktree", tree.as_str()]);
        assert_eq!(place(b, &moved.join("a.rs")), None);
        // a submodule has `core.worktree` too, and it names its own folder
        let inner = repo("inner");
        git(b, &inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let outer = repo("outer");
        let from = inner.display().to_string();
        git(
            b,
            &outer,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                from.as_str(),
                "sub",
            ],
        );
        let sub = outer.join("sub");
        assert_eq!(
            place(b, &sub.join("a.rs")).map(|p| p.top),
            Some(sub.clone())
        );
    })
    .unwrap();
}

/// A `.git` entry is written by whoever writes the folder: one that the repository does not point back to is no
/// checkout of it.
#[test]
fn a_git_entry_that_nothing_points_back_to_is_not_known() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let main = dir.join("main");
        eitri::fs::create_dir_all(b, &main).unwrap();
        git(b, &main, &["init", "-q"]);
        git(b, &main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(b, &main, &["worktree", "add", "-q", "--detach", "../w"]);
        let folder = |name: &str| {
            let at = dir.join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            at
        };
        let points = |name: &str, to: PathBuf| {
            let at = folder(name);
            let pointer = format!("gitdir: {}\n", to.display());
            eitri::fs::write(b, at.join(".git"), pointer).unwrap();
            at
        };
        let common = main.join(".git");
        let at_common = points("at-common", common.clone());
        assert_eq!(place(b, &at_common), None);
        // the same folder reached through a link
        eitri::fs::symlink(b, &at_common, dir.join("link")).unwrap();
        assert_eq!(place(b, &dir.join("link/a.rs")), None);
        // `.git` itself is a link to the repository's folder
        let linked = folder("linked");
        eitri::fs::symlink(b, &common, linked.join(".git")).unwrap();
        assert_eq!(place(b, &linked), None);
        assert_eq!(place(b, &points("at-w", common.join("worktrees/w"))), None);
        // git's own `--separate-git-dir` writes nothing that points back: git is asked about it
        let apart = folder("apart");
        let kept = format!("--separate-git-dir={}", dir.join("apart.git").display());
        git(b, &apart, &["init", "-q", kept.as_str()]);
        assert_eq!(place(b, &apart.join("a.rs")), None);
    })
    .unwrap();
}

/// A config that these reads cannot follow as git does may move the tree: the checkout is not known.
#[test]
fn a_config_that_cannot_be_read_with_certainty_is_not_known() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        for (name, more) in [
            ("include", &b"[include]\n\tpath = elsewhere\n"[..]),
            (
                "include-if",
                b"[includeIf \"gitdir:/x/\"]\n\tpath = elsewhere\n",
            ),
            ("one-line", b"[core] worktree = /elsewhere\n"),
            ("continued", b"[core]\n\tworktree = /else\\\nwhere\n"),
            ("not-utf8", b"[user]\n\tname = \xff\n"),
        ] {
            let at = dir.join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            git(b, &at, &["init", "-q"]);
            assert!(place(b, &at).is_some(), "{name}");
            let config = at.join(".git/config");
            let mut text = eitri::fs::read_to_string(b, &config).unwrap().into_bytes();
            text.extend_from_slice(more);
            eitri::fs::write(b, &config, text).unwrap();
            assert_eq!(place(b, &at), None, "{name}");
        }
    })
    .unwrap();
}
