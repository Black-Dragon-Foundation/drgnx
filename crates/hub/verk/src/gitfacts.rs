//! The git facts of a folder that `hello` and the report tools need (its worktree, HEAD, branch), read from git at
//! each call: nothing is kept, so a call never answers from facts git has since changed (fresh over cached).
//!
//! The git itself is a [`GitRun`], so a test can hold it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mimir::BoxFuture;

/// git ARGS in DIR: the first line of its output, or `None` when git fails or times out.
pub type GitRun =
    Arc<dyn Fn(PathBuf, Vec<String>) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// What git says of a folder. `top` is as git printed it; the rest is `None` when the folder is no worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub top: Option<String>,
    pub head: Option<String>,
    pub branch: Option<String>,
}

/// Reads the git facts of a folder through its [`GitRun`].
pub struct GitFacts {
    run: GitRun,
}

impl GitFacts {
    pub fn new(run: GitRun) -> Arc<GitFacts> {
        Arc::new(GitFacts { run })
    }

    /// DIR's facts as git says them now.
    pub async fn get(&self, dir: &Path) -> Facts {
        let git = |args: &[&str]| {
            (self.run)(
                dir.to_path_buf(),
                args.iter().map(|a| (*a).to_owned()).collect(),
            )
        };
        let top = git(&["rev-parse", "--show-toplevel"]).await;
        if top.is_none() {
            return Facts::default();
        }
        let (head, branch) = tokio::join!(
            git(&["rev-parse", "HEAD"]),
            git(&["branch", "--show-current"])
        );
        Facts { top, head, branch }
    }
}
