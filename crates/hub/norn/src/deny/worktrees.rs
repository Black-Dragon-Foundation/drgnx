//! An entry for a path of a repository covers that path in every checkout of it (the user, 2026-12-31). Nothing is kept:
//! each question reads git's own files. The path is compared by name first, so the disk is asked only for a candidate.
//!
//! Git links a checkout and its repository both ways, and both are asked: the checkout's `.git` file says where it
//! belongs, and the repository lists its worktrees. A `.git` file that the other side does not know says nothing: then
//! a path that ends as an entry does is denied.

use super::{EntryKind, UserEntry, fold, wildcard};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// The reason of a denial for a path of another checkout.
pub(super) const COVERED: &str = "personal notes (your deny list)";
/// The reason when it cannot be known which repository a checkout is.
pub(super) const UNKNOWN: &str = "personal notes (your deny list): which repository this checkout belongs to is not \
known; if the worktree was moved, `git worktree repair` in the main checkout says it again";

/// The most of a `.git` file, a `commondir`, a `gitdir` or a repository's `config` that is read.
const MOST: u64 = 1 << 20;

/// What the `.git` of a folder says.
enum Checkout {
    /// There is none.
    No,
    /// The folder is a checkout of the repository with this common dir.
    Of(PathBuf),
    /// There is one that cannot be read, or that its repository does not link back to.
    Unknown,
}

fn line_of(b: &saman::Blocking, file: &Path) -> std::io::Result<String> {
    Ok(eitri::read_string(b, file, MOST)
        .map_err(std::io::Error::other)?
        .trim_end()
        .to_owned())
}

/// The real path of TO as written in a file of the folder FROM.
fn real(b: &saman::Blocking, from: &Path, to: &str) -> Option<PathBuf> {
    eitri::fs::canonicalize(b, from.join(to)).ok()
}

/// `core.worktree` of the config TEXT: a submodule's way back to its checkout.
fn core_worktree(text: &str) -> Option<&str> {
    let mut core = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            core = line.eq_ignore_ascii_case("[core]");
        } else if let Some((key, value)) = line.split_once('=')
            && core
            && key.trim().eq_ignore_ascii_case("worktree")
        {
            return Some(value.trim().trim_matches('"'));
        }
    }
    None
}

/// What the `.git` of the folder TOP says.
fn checkout(b: &saman::Blocking, top: &Path) -> Checkout {
    let dotgit = top.join(".git");
    match eitri::fs::symlink_metadata(b, &dotgit) {
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Checkout::No;
        }
        Err(_) => return Checkout::Unknown,
        Ok(meta) if meta.is_dir() => {
            return eitri::fs::canonicalize(b, &dotgit).map_or(Checkout::Unknown, Checkout::Of);
        }
        Ok(_) => {}
    }
    linked(b, top, &dotgit).map_or(Checkout::Unknown, Checkout::Of)
}

/// The common dir of the checkout TOP whose `.git` is the file DOTGIT, when the repository links back to it.
fn linked(b: &saman::Blocking, top: &Path, dotgit: &Path) -> Option<PathBuf> {
    let text = line_of(b, dotgit).ok()?;
    let gitdir = real(b, top, text.strip_prefix("gitdir:")?.trim())?;
    match line_of(b, &gitdir.join("commondir")) {
        // a linked worktree: `gitdir` there names this checkout's `.git`
        Ok(common) => {
            let back = line_of(b, &gitdir.join("gitdir")).ok()?;
            let here = eitri::fs::canonicalize(b, dotgit).ok()?;
            (real(b, &gitdir, &back)? == here)
                .then(|| real(b, &gitdir, &common))
                .flatten()
        }
        // a submodule: its own repository, whose config names this checkout
        Err(_) => {
            let config = line_of(b, &gitdir.join("config")).ok()?;
            let back = real(b, &gitdir, core_worktree(&config)?)?;
            (back == eitri::fs::canonicalize(b, top).ok()?).then_some(gitdir)
        }
    }
}

/// The main checkout of the repository with the common dir COMMON; none for a bare one.
fn main_of(common: &Path) -> Option<&Path> {
    (common.file_name().is_some_and(|n| n == ".git"))
        .then(|| common.parent())
        .flatten()
}

/// The checkouts that the repository with the common dir COMMON lists: its main one and its worktrees.
fn listed(b: &saman::Blocking, common: &Path) -> Vec<PathBuf> {
    let mut tops: Vec<PathBuf> = main_of(common).map(Path::to_path_buf).into_iter().collect();
    let Ok(entries) = eitri::fs::read_dir(b, common.join("worktrees")) else {
        return tops;
    };
    tops.extend(entries.flatten().filter_map(|entry| {
        let at = entry.path();
        let dotgit = line_of(b, &at.join("gitdir")).ok()?;
        // the folder, not its `.git`: a worktree stays listed while the repository names it, also with no `.git`
        eitri::fs::canonicalize(b, at.join(dotgit).parent()?).ok()
    }));
    tops
}

/// The checkouts that the repositories of the folder entries of USER list: [`covers`] takes a path below one of them.
pub(super) fn listed_of_folders(b: &saman::Blocking, user: &[UserEntry]) -> Vec<PathBuf> {
    user.iter()
        .filter(|e| e.kind == EntryKind::Folder)
        .filter_map(|e| match checkout(b, &e.path) {
            Checkout::Of(common) => Some(listed(b, &common)),
            _ => None,
        })
        .flatten()
        .collect()
}

/// Whether TOP is a checkout of the repository with the common dir COMMON, by either side; none: it cannot be known.
/// The list is asked also when TOP's `.git` says another one: it can be replaced, and the repository still names the
/// folder.
fn same_repository(b: &saman::Blocking, top: &Path, common: &Path) -> Option<bool> {
    let says = checkout(b, top);
    if matches!(&says, Checkout::Of(c) if c == common) {
        return Some(true);
    }
    if listed(b, common).iter().any(|t| *fold(t) == *fold(top)) {
        return Some(true);
    }
    (!matches!(says, Checkout::Unknown)).then_some(false)
}

/// The nearest folder at or above PATH that has a `.git`.
fn nearest<'a>(b: &saman::Blocking, path: &'a Path) -> Option<&'a Path> {
    path.ancestors()
        .find(|at| eitri::fs::symlink_metadata(b, at.join(".git")).is_ok())
}

/// The name that a glob entry's names must match; none for a file or a folder.
fn pattern(entry: &UserEntry) -> Option<String> {
    (entry.kind == EntryKind::Glob)
        .then(|| entry.path.file_name())
        .flatten()
        .map(|n| n.to_string_lossy().into_owned())
}

/// The places where a tail of ENTRY's folder stands in the folded path PARTS, followed for a glob by a name that its
/// pattern takes: for each, the folder above the tail in the entry and the one before it in the path. By name alone.
fn places(entry: &UserEntry, parts: &[Component<'_>]) -> Vec<(PathBuf, PathBuf)> {
    let zone = fold(entry.zone());
    let zone: Vec<_> = zone.components().collect();
    let pattern = pattern(entry);
    let mut found = Vec::new();
    // a file or a folder with no tail names a whole checkout: `covers` asks that apart
    let least = usize::from(pattern.is_none());
    for k in least..zone.len() {
        let (above, tail) = zone.split_at(zone.len() - k);
        for i in 1..=parts.len().saturating_sub(k) {
            if parts[i..i + k] != *tail {
                continue;
            }
            if let Some(pattern) = &pattern
                && !parts
                    .get(i + k)
                    .is_some_and(|name| wildcard(pattern, &name.as_os_str().to_string_lossy()))
            {
                continue;
            }
            found.push((above.iter().collect(), parts[..i].iter().collect()));
        }
    }
    found
}

/// Whether the names of PATH alone say that an entry of USER can cover it from another checkout.
pub(super) fn named(user: &[UserEntry], path: &Path) -> bool {
    let path = fold(path);
    let parts: Vec<_> = path.components().collect();
    user.iter().any(|entry| !places(entry, &parts).is_empty())
}

/// Why an entry of USER covers the real path PATH through another checkout of its repository; none when none does.
pub(super) fn covers(
    b: &saman::Blocking,
    user: &[UserEntry],
    hit: impl Fn(&Path) -> bool,
    path: &Path,
) -> Option<&'static str> {
    if user.is_empty() {
        return None;
    }
    let path = fold(path);
    let parts: Vec<_> = path.components().collect();
    let mut unknown = false;
    // by name: a tail of the entry's folder stands in PATH, followed for a glob by a name that its pattern takes
    for entry in user {
        for (theirs, ours) in places(entry, &parts) {
            match checkout(b, &theirs) {
                Checkout::No => {}
                Checkout::Unknown => unknown = true,
                Checkout::Of(common) => match same_repository(b, &ours, &common) {
                    Some(true) => return Some(COVERED),
                    Some(false) => {}
                    None => unknown = true,
                },
            }
        }
    }
    // a folder that is a whole checkout, or one above repositories: no name of the path says it, so its `.git` is looked
    // for
    let folders = || user.iter().filter(|e| e.kind == EntryKind::Folder);
    let top = folders().next().and_then(|_| nearest(b, &path));
    for entry in folders() {
        let Checkout::Of(common) = checkout(b, &entry.path) else {
            continue;
        };
        // by the repository's list alone: a listed folder can have lost its `.git`, or got another one
        if listed(b, &common)
            .iter()
            .any(|other| path.starts_with(&*fold(other)))
        {
            return Some(COVERED);
        }
        match top.map(|top| checkout(b, top)) {
            Some(Checkout::Of(its)) if its == common => return Some(COVERED),
            Some(Checkout::Unknown) => unknown = true,
            _ => {}
        }
    }
    if let Some(top) = top {
        match checkout(b, top) {
            Checkout::Of(common) => {
                if hit(&common) || main_of(&common).is_some_and(&hit) {
                    return Some(COVERED);
                }
            }
            // it can be a worktree of a repository below such a folder
            Checkout::Unknown => {
                unknown |= folders().any(|e| nearest(b, &e.path).is_none());
            }
            Checkout::No => {}
        }
    }
    unknown.then_some(UNKNOWN)
}

/// The paths that ENTRY's folder or file has in the other checkouts of its repository.
pub(super) fn forms(b: &saman::Blocking, entry: &UserEntry) -> Vec<PathBuf> {
    let zone = entry.zone();
    let Some(top) = nearest(b, zone) else {
        return Vec::new();
    };
    let (Checkout::Of(common), Ok(rel)) = (checkout(b, top), zone.strip_prefix(top)) else {
        return Vec::new();
    };
    listed(b, &common)
        .into_iter()
        .filter(|other| other != top)
        .map(|other| other.join(rel))
        .collect()
}

/// Whether an entry for PATH can be one of another checkout than ROOT's own, so a look at names alone cannot say that the
/// list does not touch ROOT: one of the two is in a checkout whose `.git` is a file, or ROOT is in a checkout that the
/// repository of an entry names, or holds one.
pub(super) fn crosses(b: &saman::Blocking, root: &Path, user: &[&UserEntry]) -> bool {
    let is_linked = |at: &Path| {
        nearest(b, at).is_some_and(|top| {
            eitri::fs::symlink_metadata(b, top.join(".git")).is_ok_and(|m| !m.is_dir())
        })
    };
    let named_by_a_listed_checkout = || {
        let root = fold(root);
        // of every entry: the repository of the checkout that is nearest to its folder, a whole one or one below the top
        user.iter().any(|e| {
            let Some(top) = nearest(b, e.zone()) else {
                return false;
            };
            matches!(checkout(b, top), Checkout::Of(common)
            if listed(b, &common).iter().any(|at| {
                let at = fold(at);
                root.starts_with(&*at) || at.starts_with(&*root)
            }))
        })
    };
    !user.is_empty()
        && (is_linked(root)
            || user.iter().any(|e| is_linked(e.zone()))
            || named_by_a_listed_checkout())
}
