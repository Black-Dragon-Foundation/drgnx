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
pub fn place(b: &saman::Blocking, at: &Path) -> Option<Place> {
    let there = at
        .ancestors()
        .find_map(|a| eitri::fs::canonicalize(b, a).ok())?;
    for top in there.ancestors() {
        let dot = top.join(".git");
        let Ok(kind) = eitri::fs::symlink_metadata(b, &dot) else {
            continue;
        };
        // git's own folder is in no checkout
        if there.strip_prefix(top).is_ok_and(|r| r.starts_with(".git")) {
            return None;
        }
        let found = stofn::gitdirs::git_dirs(b, top)
            .filter(|(own, _)| eitri::fs::is_file(b, own.join("HEAD")));
        match found {
            Some((own, common)) => return linked(b, top, &own, common),
            // git goes on past a folder that is no repository, and stops at a pointer that leads nowhere
            None if kind.is_dir() => {}
            None => return None,
        }
    }
    None
}

/// TOP with its git folder OWN in COMMON. A linked worktree is one only when the repository points back to it, as
/// `git worktree list` does: a `.git` file is written by whoever writes the folder.
fn linked(b: &saman::Blocking, top: &Path, own: &Path, common: PathBuf) -> Option<Place> {
    let own = eitri::fs::canonicalize(b, own).ok()?;
    let main = if own == common {
        if redirected(b, top, &own) {
            return None;
        }
        top.to_path_buf()
    } else {
        if own.parent() != Some(common.join("worktrees").as_path()) {
            return None;
        }
        let back = eitri::fs::read_to_string(b, own.join("gitdir")).ok()?;
        let back = eitri::fs::canonicalize(b, own.join(back.trim())).ok()?;
        if back != top.join(".git") {
            return None;
        }
        match common.parent() {
            Some(main) if common.ends_with(".git") => main.to_path_buf(),
            _ => common.clone(),
        }
    };
    Some(Place {
        top: top.to_path_buf(),
        main,
        common,
    })
}

/// Whether the git folder OWN says in `core.worktree` that its tree is not TOP. A submodule says it too, and names its
/// own folder.
fn redirected(b: &saman::Blocking, top: &Path, own: &Path) -> bool {
    let Ok(config) = eitri::fs::read_to_string(b, own.join("config")) else {
        return false;
    };
    let mut core = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            core = line.eq_ignore_ascii_case("[core]");
        } else if core
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("worktree")
        {
            let tree = own.join(value.trim().trim_matches('"'));
            return eitri::fs::canonicalize(b, tree).ok().as_deref() != Some(top);
        }
    }
    false
}

#[cfg(test)]
mod tests;
