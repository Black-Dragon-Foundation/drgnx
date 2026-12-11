//! What the records ask of git: a command's output in a repository, the main checkout of a worktree, and the commits a
//! ledger's mark names.

use std::path::{Path, PathBuf};

/// A commit a ledger names: its full sha, its time and its subject.
pub(super) struct GitCommit {
    pub(super) sha: String,
    pub(super) date: i64,
    pub(super) subject: String,
}

/// What `git ARGS` prints in REPO, or none when it fails.
pub(crate) fn git_out(b: &saman::Blocking, repo: &Path, args: &[&str]) -> Option<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output(b)
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The main checkout of the repository DIR is in (never a linked worktree, which may go).
pub(super) fn main_repo(b: &saman::Blocking, dir: &Path) -> Option<PathBuf> {
    let common = git_out(
        b,
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common);
    Some(if common.file_name().is_some_and(|n| n == ".git") {
        common.parent()?.to_path_buf()
    } else {
        common
    })
}

fn git_log(b: &saman::Blocking, repo: &Path, args: &[&str]) -> Vec<GitCommit> {
    let mut a = vec!["log", "--format=%H%x09%ct%x09%s"];
    a.extend_from_slice(args);
    git_out(b, repo, &a)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            Some(GitCommit {
                sha: p.next()?.to_owned(),
                date: p.next()?.parse().ok()?,
                subject: p.next().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// The commits a mark names (`A..B`: the commits after A up to B; one sha: that commit) in the first of REPOS that has
/// them: (the repo, the commits).  None when no repository has them (the range is stale).
pub(super) fn resolve_commits(
    b2: &saman::Blocking,
    repos: &[PathBuf],
    named: &[String],
) -> Option<(PathBuf, Vec<GitCommit>)> {
    repos.iter().find_map(|repo| {
        let has = |sha: &str| {
            git_out(b2, repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some()
        };
        match named {
            [a, b] if has(a) && has(b) => {
                Some((repo.clone(), git_log(b2, repo, &[&format!("{a}..{b}")])))
            }
            [one] if has(one) => Some((repo.clone(), git_log(b2, repo, &["-1", one]))),
            _ => None,
        }
    })
}
