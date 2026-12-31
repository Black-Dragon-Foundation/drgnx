//! What each task in review changed, for the clash rules.
//!
//! A task's diff is a function of its base and of what its tip is read from ([`RunGit::tip`]: the branch's ref file and,
//! for a snapshot, its bundle), so it is kept by these and git runs only when one of them moves (2026-12-31: a running
//! plan started git for each task in review every 2 seconds, with nothing changed). A diff that fails is kept too, or it
//! would run again at each step.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;

use super::clash::FileDiff;
use super::{RunGit, TaskTree};

type Files = BTreeMap<String, FileDiff>;

/// The diffs kept, by task id (none for a task: git could not tell).
#[derive(Default)]
pub struct Diffs(Mutex<HashMap<String, Kept>>);

/// The base, the tip, and what was read at them.
type Kept = (String, String, Option<Files>);

impl Diffs {
    /// The changed files of TASK's TREE; none when git cannot tell.
    pub async fn of(
        &self,
        git: &dyn RunGit,
        repo: &Path,
        tree: &TaskTree,
        task: &str,
    ) -> Option<Files> {
        let tip = git.tip(repo, tree).await;
        if let Some(tip) = &tip {
            let kept = saman::lock(&self.0);
            let same = kept
                .get(task)
                .filter(|(base, at, _)| *base == tree.base && at == tip);
            if let Some((_, _, files)) = same {
                return files.clone();
            }
        }
        let files = git.diffs(repo, tree).await.ok();
        if let Some(tip) = tip {
            let entry = (tree.base.clone(), tip, files.clone());
            saman::lock(&self.0).insert(task.to_owned(), entry);
        }
        files
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::runner::{Gate, GitFuture, TreeMode, TrialResult};

    /// A git that says TIP for each branch and counts its diffs.
    struct Counting {
        tip: Mutex<Option<String>>,
        ran: AtomicU32,
    }

    impl RunGit for Counting {
        fn task_worktree<'a>(
            &'a self,
            _: &'a Path,
            _: &'a str,
            _: &'a str,
            _: &'a str,
        ) -> GitFuture<'a, TaskTree> {
            unreachable!("not asked")
        }
        fn merge_gate<'a>(&'a self, _: &'a Path, _: &'a TaskTree) -> GitFuture<'a, Gate> {
            unreachable!("not asked")
        }
        fn trial_merge<'a>(&'a self, _: &'a Path, _: &'a [String]) -> GitFuture<'a, TrialResult> {
            unreachable!("not asked")
        }
        fn tip<'a>(
            &'a self,
            _: &'a Path,
            _: &'a TaskTree,
        ) -> std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
            let tip = saman::lock(&self.tip).clone();
            Box::pin(async move { tip })
        }
        fn diffs<'a>(&'a self, _: &'a Path, _: &'a TaskTree) -> GitFuture<'a, Files> {
            self.ran.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Files::new()) })
        }
    }

    /// [D] pure: with no base or tip moved, no diff starts again.
    #[test]
    fn a_diff_runs_again_only_when_its_base_or_tip_moves() {
        saman::block_on_current(async {
            let git = Counting {
                tip: Mutex::new(Some("a".into())),
                ran: AtomicU32::new(0),
            };
            let mut tree = TaskTree {
                path: PathBuf::new(),
                branch: "job/j-1".into(),
                base: "base".into(),
                mode: TreeMode::Worktree,
            };
            let diffs = Diffs::default();
            let ran = || git.ran.load(Ordering::SeqCst);
            let repo = Path::new("/r");
            for _ in 0..10 {
                assert!(diffs.of(&git, repo, &tree, "task:1").await.is_some());
            }
            assert_eq!(ran(), 1);
            *saman::lock(&git.tip) = Some("b".into());
            diffs.of(&git, repo, &tree, "task:1").await;
            tree.base = "base2".into();
            diffs.of(&git, repo, &tree, "task:1").await;
            diffs.of(&git, repo, &tree, "task:1").await;
            assert_eq!(ran(), 3);
            *saman::lock(&git.tip) = None;
            diffs.of(&git, repo, &tree, "task:1").await;
            diffs.of(&git, repo, &tree, "task:1").await;
            assert_eq!(ran(), 5, "a tip that is not known is asked each time");
        })
    }
}
