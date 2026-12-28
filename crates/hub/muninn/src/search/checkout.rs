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

/// Whether AT or a folder above it has a `.git` entry: with no [`place`] for it, only git can say what it is.
pub fn in_repository(b: &saman::Blocking, at: &Path) -> bool {
    at.ancestors()
        .any(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())
}

/// TOP, a real path, with its git folder OWN in COMMON. Whoever writes a folder writes its `.git` entry, so the git
/// folder must say itself that TOP is its tree: a linked worktree's folder points back to it, as `git worktree list`
/// reads it; any other is TOP's own `.git` folder, or names TOP in `core.worktree`, as a submodule's does.
fn linked(b: &saman::Blocking, top: &Path, own: &Path, common: PathBuf) -> Option<Place> {
    let own = eitri::fs::canonicalize(b, own).ok()?;
    let main = if own == common {
        match configured_tree(b, &own)? {
            None if own == top.join(".git") => {}
            Some(tree) if eitri::fs::canonicalize(b, own.join(&tree)).ok()? == top => {}
            _ => return None,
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

/// The `core.worktree` of the git folder OWN (inner none: it sets none). None: these reads cannot say it with certainty
/// as git reads it (not UTF-8, an include, a key on its section's line, a continued or quoted value, a config of the
/// worktree that speaks of it).
fn configured_tree(b: &saman::Blocking, own: &Path) -> Option<Option<String>> {
    let read = |name: &str| match eitri::fs::read_to_string(b, own.join(name)) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    };
    if read("config.worktree")?
        .to_ascii_lowercase()
        .contains("worktree")
    {
        return None;
    }
    let (mut core, mut tree) = (false, None);
    for line in read("config")?.lines().map(str::trim) {
        if line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if let Some(header) = line.strip_prefix('[') {
            let (name, rest) = header.split_once(']')?;
            let rest = rest.trim_start();
            if !(rest.is_empty() || rest.starts_with(['#', ';']))
                || name.to_ascii_lowercase().starts_with("include")
            {
                return None;
            }
            core = name.eq_ignore_ascii_case("core");
        } else if core
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("worktree")
        {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            if value.contains(['"', '\\', '#', ';']) {
                return None;
            }
            tree = Some(value.to_owned());
        }
    }
    Some(tree)
}

#[cfg(test)]
mod tests;
