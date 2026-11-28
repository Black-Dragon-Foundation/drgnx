//! The ref watcher on fixture repositories: a merge lands when its head is in an integration branch, never in another
//! branch, and a branch moving back keeps what landed.
//! test-pattern: D (a temp repository and work.db; git through the hub's own process seam).

use super::*;
use crate::records::fixture::fix;
use norn::write::merges::{self, MergeState, NewMerge};
use std::path::PathBuf;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository: `main` and `rel/0.1.0` at one commit, `next` beside them, and `task/a` one commit ahead.  Its folder
/// and `task/a`'s head.
fn repo(dir: &Path) -> (PathBuf, String) {
    let r = dir.join("repo");
    std::fs::create_dir_all(&r).unwrap();
    git(&r, &["init", "-q", "-b", "main"]);
    crate::fsio::write(r.join("a.txt"), "a\n").unwrap();
    git(&r, &["add", "-A"]);
    git(&r, &["commit", "-q", "-m", "one"]);
    git(&r, &["branch", "rel/0.1.0"]);
    git(&r, &["branch", "next"]);
    git(&r, &["checkout", "-q", "-b", "task/a"]);
    crate::fsio::write(r.join("b.txt"), "b\n").unwrap();
    git(&r, &["add", "-A"]);
    git(&r, &["commit", "-q", "-m", "two"]);
    let head = git(&r, &["rev-parse", "HEAD"]);
    (r, head)
}

/// BRANCH merged into INTO (a merge commit): INTO's new head.
fn merge_into(r: &Path, branch: &str, into: &str) -> String {
    git(r, &["checkout", "-q", into]);
    git(r, &["merge", "-q", "--no-ff", "-m", "merge", branch]);
    git(r, &["rev-parse", "HEAD"])
}

async fn queue(db: &CoordDb, target: &str, head: &str) -> String {
    let m = NewMerge {
        branch: "task/a".into(),
        head: head.into(),
        target: target.into(),
        tasks: vec!["task:x".into()],
        waits_for: vec![],
    };
    let u = norn::scope::Caller::user();
    db.write(u.tx_meta("test"), move |tx| Ok(merges::add(tx, &u, m)?))
        .await
        .unwrap()
}

async fn state(db: &CoordDb, id: &str) -> MergeState {
    let id = id.to_owned();
    db.read(move |c| {
        Ok(merges::list(c)?
            .into_iter()
            .find(|m| m.id == id)
            .map(|m| m.state))
    })
    .await
    .unwrap()
    .expect("the merge is listed")
}

fn branches() -> Vec<String> {
    vec!["rel/0.1.0".into(), "main".into()]
}

#[test]
fn a_merged_branch_marks_its_merge_landed() {
    saman::block_on_current(async move {
        let f = fix();
        let (r, head) = repo(f._dir.path());
        let id = queue(&f.db, "rel/0.1.0", &head).await;
        // not merged yet: nothing lands (rel is an ancestor of the branch, not the other way round)
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        assert_eq!(state(&f.db, &id).await, MergeState::Queued);
        let sha = merge_into(&r, "task/a", "rel/0.1.0");
        let landed = on_git_event(&f.db, &r, &branches()).await.unwrap();
        assert_eq!(
            landed,
            [Landed {
                merge: id.clone(),
                target: "rel/0.1.0".into(),
                sha: sha.clone(),
                tasks: vec!["task:x".into()],
            }]
        );
        assert!(
            matches!(state(&f.db, &id).await, MergeState::Landed { sha: s, .. } if s == sha),
            "landed at the target's head"
        );
        // a second event lands nothing again
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
    })
}

#[test]
fn a_merge_into_a_non_integration_branch_lands_nothing() {
    saman::block_on_current(async move {
        let f = fix();
        let (r, head) = repo(f._dir.path());
        let id = queue(&f.db, "next", &head).await;
        merge_into(&r, "task/a", "next");
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        assert_eq!(state(&f.db, &id).await, MergeState::Queued);
    })
}

#[test]
fn a_branch_moving_back_keeps_landed_and_warns() {
    saman::block_on_current(async move {
        let f = fix();
        let (r, head) = repo(f._dir.path());
        let id = queue(&f.db, "rel/0.1.0", &head).await;
        let sha = merge_into(&r, "task/a", "rel/0.1.0");
        assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap().len(), 1);
        // rel is reset to before the merge
        git(&r, &["reset", "-q", "--hard", "HEAD~1"]);
        for _ in 0..2 {
            assert_eq!(on_git_event(&f.db, &r, &branches()).await.unwrap(), []);
        }
        assert!(
            matches!(state(&f.db, &id).await, MergeState::Landed { sha: s, .. } if s == sha),
            "still landed"
        );
        let id2 = id.clone();
        let notes: Vec<String> = f
            .db
            .read(move |c| {
                let mut st = c.prepare(
                    "select n.body from entity n join link l on l.src = n.n join entity m on m.n = l.dst \
                     where l.kind = 'about' and m.id = ?1 and json_extract(n.data, '$.kind') = 'rule'",
                )?;
                let rows = st
                    .query_map([&id2], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(notes.len(), 1, "warned once: {notes:?}");
        assert!(notes[0].contains("no longer in rel/0.1.0"), "{notes:?}");
    })
}
