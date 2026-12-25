//! A worktree's key: what the project's watcher tags the tree's events with and what the index's overlays are keyed by.

use std::io;
use std::path::Path;

/// The checkout at ROOT whose git folder is GIT, by its true names and with its key. The one way to name a checkout: the
/// index and the feed get the same key for it however a caller wrote the path (a `/.` at its end, a link on the way), so it
/// is one tree for the watcher, which gives an event to one tree.
pub fn checkout(b: &saman::Blocking, root: &Path, git: &Path) -> io::Result<hrafn::TreeSpec> {
    let root = eitri::fs::canonicalize(b, root)?;
    let gitdir = eitri::fs::canonicalize(b, git)?;
    Ok(hrafn::TreeSpec {
        key: worktree_key(&root, &gitdir),
        root,
        gitdir,
    })
}

/// The key of the worktree at ROOT whose git folder is GIT: the first 16 bytes of the SHA-256 of the root's bytes, a zero
/// byte and the git folder's bytes, in hex. It is the id the edit history gave a worktree before the streams replaced it.
fn worktree_key(root: &Path, git: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(root.as_os_str().as_encoded_bytes());
    h.update([0]);
    h.update(git.as_os_str().as_encoded_bytes());
    h.finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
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
