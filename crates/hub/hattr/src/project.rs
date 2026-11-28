//! The project id: what the per-project settings levels and the search index are keyed by.

use sha2::{Digest, Sha256};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use stofn::proc::Command;

/// The top level of the working tree ROOT is in, if it is one.
fn toplevel(root: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// The project of ROOT: its main checkout's real path and its id (the first 16 hex characters of the sha256 of that
/// path). Every worktree of one repository has the same project; a folder that is not a repository is its own.
/// Blocking: runs git.
pub fn project_id(root: &Path) -> io::Result<(PathBuf, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()?;
    let main = if out.status.success() {
        let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        match common.file_name() {
            Some(n) if n == ".git" => common.parent().map_or(common.clone(), Path::to_path_buf),
            _ => common, // a bare repository
        }
    } else {
        root.to_path_buf()
    };
    // a main checkout that holds nothing but its `.git` (or is not there: a worktree mounted alone, beside the repo's
    // git dir) has no files to index: the worktree is its own project
    let hollow =
        !std::fs::read_dir(&main).is_ok_and(|d| d.flatten().any(|e| e.file_name() != ".git"));
    let main = if hollow && let Some(top) = toplevel(root) {
        top
    } else {
        main
    };
    let real = std::fs::canonicalize(main)?;
    let id = id_of(&real);
    Ok((real, id))
}

/// The id of the folder PATH as it is written: the first 16 hex characters of the sha256 of its bytes.
pub fn id_of(path: &Path) -> String {
    let sum = Sha256::digest(path.as_os_str().as_bytes());
    sum.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// [`project_id`], except that a folder that is gone (or cannot be read) is its own project, by the id of its path as
/// given: a record of a deleted folder still finds its settings. Blocking: runs git.
pub fn project_id_or_path(root: &Path) -> (PathBuf, String) {
    project_id(root).unwrap_or_else(|_| (root.to_path_buf(), id_of(root)))
}
