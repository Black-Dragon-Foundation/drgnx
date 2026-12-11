//! The git checkout a file is in, read from the `.git` entries alone: no git runs, in no agent's tree (the presence
//! model's, the plan runner's predictions' and the edit history's question).

use std::path::{Path, PathBuf};

/// The top folder of the git checkout FILE (an absolute path, by its true name) is in. A place, never an identity: which
/// project a checkout is in is norn's table's to say (`norn::project::Door`), and nothing is derived from a path.
pub fn checkout_top(b: &saman::Blocking, file: &Path) -> Option<PathBuf> {
    top_and_main(b, file).map(|(top, _)| top)
}

/// The main checkout (real path) of the repository FILE is in: for a linked worktree, the checkout whose `.git` it
/// shares.  Read as [`checkout_top`] reads.
pub fn main_checkout(b: &saman::Blocking, file: &Path) -> Option<PathBuf> {
    top_and_main(b, file).map(|(_, main)| main)
}

/// FILE's checkout top folder and its main checkout's real path.
fn top_and_main(b: &saman::Blocking, file: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = file.parent()?;
    loop {
        let dotgit = dir.join(".git");
        if let Ok(meta) = eitri::fs::symlink_metadata(b, &dotgit) {
            let common = if meta.is_dir() {
                dotgit
            } else {
                // a linked worktree (or a submodule): `gitdir: DIR`, whose `commondir` names the shared one
                let text = eitri::fs::read_to_string(b, &dotgit).ok()?;
                let gitdir = dir.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
                match eitri::fs::read_to_string(b, gitdir.join("commondir")) {
                    Ok(c) => gitdir.join(c.trim()),
                    Err(_) => gitdir,
                }
            };
            let common = eitri::fs::canonicalize(b, common).ok()?;
            let main = match common.file_name() {
                Some(n) if n == ".git" => common.parent()?.to_path_buf(),
                _ => common,
            };
            return Some((dir.to_path_buf(), main));
        }
        dir = dir.parent()?;
    }
}
