//! The git checkout a file is in, read from the `.git` entries alone: no git runs, in no agent's tree (the presence
//! model's, the plan runner's predictions' and the edit history's question).

use std::path::{Path, PathBuf};

/// The git checkout FILE (an absolute path, by its true name) is in: its top folder and the key of its repository (16
/// hex digits of the sha256 of the main checkout's real path; every linked worktree of a repository has its main
/// checkout's). A grouping key for "the same repository" (presence, the file keys), not a project's id: that is minted
/// by norn's table (`norn::project::Door`) and is never derived from a path.
pub fn checkout_of(file: &Path) -> Option<(PathBuf, String)> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let (top, main) = top_and_main(file)?;
    let sum = Sha256::digest(main.as_os_str().as_bytes());
    let id = sum.iter().take(8).map(|b| format!("{b:02x}")).collect();
    Some((top, id))
}

/// The main checkout (real path) of the repository FILE is in: for a linked worktree, the checkout whose `.git` it
/// shares.  Read as [`checkout_of`] reads.
pub fn main_checkout(file: &Path) -> Option<PathBuf> {
    top_and_main(file).map(|(_, main)| main)
}

/// FILE's checkout top folder and its main checkout's real path.
fn top_and_main(file: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = file.parent()?;
    loop {
        let dotgit = dir.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dotgit) {
            let common = if meta.is_dir() {
                dotgit
            } else {
                // a linked worktree (or a submodule): `gitdir: DIR`, whose `commondir` names the shared one
                let text = eitri::fs::read_to_string(&dotgit).ok()?;
                let gitdir = dir.join(text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim());
                match eitri::fs::read_to_string(gitdir.join("commondir")) {
                    Ok(c) => gitdir.join(c.trim()),
                    Err(_) => gitdir,
                }
            };
            let common = std::fs::canonicalize(common).ok()?;
            let main = match common.file_name() {
                Some(n) if n == ".git" => common.parent()?.to_path_buf(),
                _ => common,
            };
            return Some((dir.to_path_buf(), main));
        }
        dir = dir.parent()?;
    }
}
