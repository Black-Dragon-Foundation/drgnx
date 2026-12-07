//! A worktree's key: what the project's watcher tags the tree's events with and what the index's overlays are keyed by.

use std::path::Path;

/// The key of the worktree at ROOT whose git folder is GIT: the first 16 bytes of the SHA-256 of the root's bytes, a zero
/// byte and the git folder's bytes, in hex. The paths are as given (not resolved): the watcher and the feed name a tree by
/// the same key. It is the id the edit history gave a worktree before the streams replaced it.
pub fn worktree_key(_root: &Path, _git: &Path) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::worktree_key;
    use std::path::Path;

    // pattern: D
    #[test]
    fn worktree_key_matches_the_old_id() {
        assert_eq!(
            worktree_key(Path::new("/a/b"), Path::new("/a/b/.git")),
            "c368977cea8c9d9154d22823c5e173a8"
        );
        assert_eq!(
            worktree_key(Path::new("/r/wt/x"), Path::new("/r/.git/worktrees/x")),
            "9e07c9ab6c0f3121da137cb1085f2742"
        );
    }
}
