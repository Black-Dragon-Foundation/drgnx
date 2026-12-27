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
