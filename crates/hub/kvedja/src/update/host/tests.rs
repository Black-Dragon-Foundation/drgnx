use super::*;

/// Run the shell SCRIPT in DIR, panicking on failure.
fn sh(b: &saman::Blocking, dir: &Path, script: &str) {
    let out = stofn::proc::Command::new("/bin/sh")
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
}

fn status(v: Value) -> HubStatus {
    serde_json::from_value(v).unwrap()
}

/// [D] A hub whose `status` is not read (an older shape, or no answer) but whose lock is held is a running hub: the
/// update stops it. Only a free lock and no answer means no hub.
#[test]
fn a_held_lock_is_a_running_hub_whatever_its_status_says() {
    let old = status(json!({"pid": 7}));
    let held = hub_from(Some(old.clone()), false).expect("the lock is held: a hub runs");
    assert_eq!(held.commit, "");
    assert!(
        hub_from(None, false).is_some(),
        "status unreadable, lock held"
    );
    assert!(
        hub_from(None, true).is_none(),
        "no answer and a free lock: no hub"
    );
    assert!(
        hub_from(Some(old), true).is_none(),
        "a stale status and a free lock"
    );
    let now =
        status(json!({"pid": 7, "runtime": {"version": "v", "commit": "c1"}, "busy": ["s1"]}));
    let seen = hub_from(Some(now), false).unwrap();
    assert_eq!(
        (seen.commit.as_str(), seen.busy),
        ("c1", vec!["s1".to_string()])
    );
}

/// [D] A commit is asked by worktree when the folder the update runs in holds exactly that commit, unchanged.
#[test]
fn a_clean_worktree_at_the_commit_is_found_from_a_subfolder() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        eitri::fs::create_dir_all(b, top.join("sub")).unwrap();
        sh(
            b,
            &top,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
         && git config commit.gpgsign false && printf 'one\\n' > a.txt && git add . \
         && git commit -q -m init && git rev-parse HEAD > ../sha",
        );
        let sha = eitri::fs::read_to_string(b, tmp.path().join("sha")).unwrap();
        let sha = sha.trim();
        let found = clean_worktree_at(b, &top.join("sub"), sha)
            .expect("HEAD is the commit, nothing changed");
        assert_eq!(
            eitri::fs::canonicalize(b, found).unwrap(),
            eitri::fs::canonicalize(b, &top).unwrap()
        );
        assert_eq!(
            clean_worktree_at(b, &top, &"0".repeat(40)),
            None,
            "another commit"
        );
        eitri::fs::write(b, top.join("a.txt"), "two\n").unwrap();
        assert_eq!(
            clean_worktree_at(b, &top, sha),
            None,
            "a changed tree is not the commit"
        );
    })
    .unwrap();
}
