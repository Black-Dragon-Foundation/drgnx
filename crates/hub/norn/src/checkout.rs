//! The git checkout a file is in, read from the `.git` entries alone: no git runs, in no agent's tree (the presence
//! model's, the plan runner's predictions', the edit history's and the deny list's question). It is the one owner of
//! which files a path can mean ([`names`]): the list names a file in one checkout, and a record or a text of drgnx can
//! name the same file from a linked worktree.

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

/// [`checkout_top`] and [`main_checkout`] of the folder DIR, which may be the top itself. `Some(None)`: DIR is in no
/// checkout. `None`: a `.git` at or above it cannot be followed.
pub fn of_folder(b: &saman::Blocking, dir: &Path) -> Option<Option<(PathBuf, PathBuf)>> {
    let marked = dir
        .ancestors()
        .any(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok());
    if !marked {
        return Some(None);
    }
    top_and_main(b, &dir.join(".git")).map(Some)
}

/// Every path that PATH (absolute) can mean, its true name first: a file of a linked worktree is also the main
/// checkout's file, by the worktree's own `.git`, and by the folder `CHECKOUT/.claude/worktrees/NAME` that drgnx makes
/// its worktrees in, which also holds when the worktree is gone. A pointer that an agent wrote only adds a name; the
/// path itself is always judged. HOME is the main checkout of the project of whoever names the path, when known.
///
/// The flag is false when the names may not be all of them: a `.git` above the path cannot be followed, or the path's
/// folder is gone and nothing says which checkout it was in. Who asks for a list then keeps the path out.
pub fn names(b: &saman::Blocking, path: &Path, home: Option<&Path>) -> (Vec<PathBuf>, bool) {
    let path = crate::deny::resolve(b, path).unwrap_or_else(|| path.to_owned());
    let mut names = vec![path.clone()];
    let worktrees = path.ancestors().find(|a| a.ends_with(".claude/worktrees"));
    if let Some(folder) = worktrees
        && let Some(main) = folder.parent().and_then(Path::parent)
        && let Ok(under) = path.strip_prefix(folder)
    {
        let file: PathBuf = under.components().skip(1).collect();
        if !file.as_os_str().is_empty() {
            names.push(main.join(file));
        }
    }
    let Some(folder) = path.parent() else {
        return (names, true);
    };
    let Some(at) = of_folder(b, folder) else {
        return (names, false);
    };
    if let Some((top, main)) = &at
        && top != main
        && let Ok(file) = path.strip_prefix(top)
    {
        names.push(main.join(file));
    }
    let all = worktrees.is_some()
        || eitri::fs::symlink_metadata(b, folder).is_ok()
        || match home {
            // the folder was in the project's own checkout, or in another checkout of the same repository
            Some(home) => {
                let home = crate::deny::resolve(b, home).unwrap_or_else(|| home.to_owned());
                path.starts_with(&home)
                    || at.as_ref().is_some_and(|(_, main)| {
                        of_folder(b, &home)
                            .flatten()
                            .is_some_and(|(_, theirs)| theirs == *main)
                    })
            }
            None => at.is_some(),
        };
    (names, all)
}

/// PATH as written, and without each suffix that can follow a file's name: a line (`:12`), a commit or a hash
/// (`@abc1234`) and a section (`#Name`), as a research locator ([`crate::write::research`]) and an anchor
/// ([`crate::write::memory::Anchor`]) write them. A name may hold these characters, so each cut is one more file that the
/// path can mean, never one in its place.
pub fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_owned()];
    if let Some(text) = path.to_str() {
        forms.extend(
            text.match_indices([':', '@', '#'])
                .map(|(at, _)| &text[..at])
                .filter(|head| !head.is_empty() && !head.ends_with(['/', '~']))
                .map(PathBuf::from),
        );
    }
    forms
}

/// The folder that the pattern PATH names its files below: its part before the first wildcard. None for a path with no
/// wildcard.
pub fn pattern_folder(path: &Path) -> Option<PathBuf> {
    let wild = |c: &std::path::Component<'_>| {
        c.as_os_str()
            .to_string_lossy()
            .contains(['*', '?', '[', '{'])
    };
    path.components()
        .any(|c| wild(&c))
        .then(|| path.components().take_while(|c| !wild(c)).collect())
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
