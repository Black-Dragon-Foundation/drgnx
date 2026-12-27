//! Which checkout a folder is in, from git's own files: no git process.

use std::path::{Path, PathBuf};

/// A checkout, each path by its real name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The top folder of the checkout.
    pub top: PathBuf,
    /// The main checkout of its repository: [`Place::top`] unless this one is a linked worktree; the common folder itself
    /// when the repository is bare.
    pub main: PathBuf,
    /// The common git folder: one for a repository and all its worktrees.
    pub common: PathBuf,
}

/// The checkout that AT, a path that need not exist, is in.
pub fn place(_b: &saman::Blocking, _at: &Path) -> Option<Place> {
    None
}

#[cfg(test)]
mod tests;
