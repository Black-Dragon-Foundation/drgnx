//! Which checkout a `worktree` argument is, and whether the session may read it. It is given by its folder name or by its
//! absolute path.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mimir::{ArgsError, Fail};
use muninn::search::checkout::{in_repository, place};
use serde_json::json;

use super::{SearchCtx, arg_err};

/// The shape of a `worktree` argument: a checkout's folder name, or an absolute path with no `..` part; 1 to 500
/// characters. Which checkout that is, and whether it may be read, is [`view_root`]'s question.
pub(super) fn worktree_ok(w: &Option<String>) -> Result<(), ArgsError> {
    match w {
        Some(p)
            if p.is_empty()
                || p.len() > 500
                || (p.contains('/') && !p.starts_with('/'))
                || p.contains('\0')
                || p.split('/').any(|c| c == "..") =>
        {
            Err(arg_err("worktree", WORKTREE_RULE))
        }
        _ => Ok(()),
    }
}

const WORKTREE_RULE: &str = "the folder name or the absolute path (no ..) of a worktree that `git worktree list` names for this project, or (for the `code` tool) of the main checkout or a worktree of a registered project inside your folder (the hub indexes it: `code op=index`)";

/// The worktree of PINNED's repository that GIVEN is, by its real name; None when GIVEN is none (another repository, a
/// plain folder, a subfolder, a folder that is gone). Read from git's files ([`place`]), so a question runs no git;
/// git's own list is asked only where the files of a repository do not say.
fn listed_worktree(b: &saman::Blocking, pinned: &Path, given: &Path) -> Option<PathBuf> {
    let want = eitri::fs::canonicalize(b, given).ok()?;
    let pinned = eitri::fs::canonicalize(b, pinned).ok()?;
    if want == pinned {
        return Some(want);
    }
    let found = match (place(b, &want), place(b, &pinned)) {
        (Some(it), Some(ours)) => {
            // a main checkout is the pinned repository's own, never another folder that names its git folder
            it.top == want && it.common == ours.common && (it.main != want || it.main == ours.main)
        }
        // a bare repository has no `.git` of its own: its worktrees name it, wherever they are
        (Some(it), None) if it.common == pinned => it.top == want,
        (it, ours) => {
            let unsure = |found: bool, at: &Path| !found && in_repository(b, at);
            (unsure(it.is_some(), &want) || unsure(ours.is_some(), &pinned))
                && git_worktrees(b, &pinned).contains(&want)
        }
    };
    found.then_some(want)
}

/// The main checkout and the worktrees of the repository of AT, as `git worktree list` names them, the main one first;
/// none when git says nothing of AT.
fn git_worktrees(b: &saman::Blocking, at: &Path) -> Vec<PathBuf> {
    let out = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(at)
        .args(["worktree", "list", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output(b);
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .filter_map(|p| eitri::fs::canonicalize(b, p).ok())
        .collect()
}

/// The main checkout of the repository that GIVEN is a worktree of, and GIVEN by its real name; None when GIVEN is no
/// worktree of a repository or its main checkout is not inside HOME.
fn nested_worktree(b: &saman::Blocking, home: &Path, given: &Path) -> Option<(PathBuf, PathBuf)> {
    let want = eitri::fs::canonicalize(b, given).ok()?;
    let home = eitri::fs::canonicalize(b, home).ok()?;
    let main = match place(b, &want) {
        Some(found) => (found.top == want).then_some(found.main)?,
        // the files do not say: the folder's `.git` entry claims a repository, and git is asked in that one only, and
        // only when it lies inside HOME; never in the folder that is judged
        None => {
            let (_, common) = stofn::gitdirs::git_dirs(b, &want)?;
            let main = match common.parent() {
                Some(main) if common.ends_with(".git") => main.to_path_buf(),
                _ => common,
            };
            let main = eitri::fs::canonicalize(b, main).ok()?;
            (main.starts_with(&home) && git_worktrees(b, &main).contains(&want)).then_some(main)?
        }
    };
    main.starts_with(home).then_some((main, want))
}

/// Whether the hub indexes the project whose main checkout is MAIN (`search/list` names it): asked at each call, never
/// kept.
async fn indexed(ctx: &SearchCtx, main: PathBuf) -> Result<bool, Fail> {
    if let Some(known) = ctx.backend.indexed(&main).await {
        return Ok(known);
    }
    let list = ctx.backend.call("search/list", json!({})).await?;
    let roots: Vec<PathBuf> = list["roots"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|r| r["root"].as_str().map(PathBuf::from))
                .collect()
        })
        .unwrap_or_default();
    eykt::clock::blocking(move |b| {
        let Ok(want) = eitri::fs::canonicalize(b, &main) else {
            return false;
        };
        roots
            .iter()
            .any(|r| eitri::fs::canonicalize(b, r).is_ok_and(|c| c == want))
    })
    .await
    .map_err(|e| Fail::failed(e.to_string()))
}

/// The root a tool answers for: the pinned root, or WORKTREE when `git worktree list` of the pinned root names it, or
/// (the `code` tool: [`SearchCtx::home`]) when it is the main checkout or a worktree of a project the hub indexes whose
/// main checkout lies inside the agent's folder. This is the one place that says which roots a session may read: an
/// agent still cannot ask about another project or a folder outside its own. The hub gives a linked worktree's
/// questions its overlay's view.
pub(super) async fn view_root(ctx: &SearchCtx, worktree: Option<&str>) -> Result<PathBuf, Fail> {
    let Some(w) = worktree else {
        return Ok(ctx.root.clone());
    };
    let given = match w.contains('/') {
        true => PathBuf::from(w),
        false => by_name(ctx, w).await?,
    };
    let (pinned, own) = (ctx.root.clone(), given.clone());
    let listed = eykt::clock::blocking(move |b| listed_worktree(b, &pinned, &own))
        .await
        .map_err(|e| Fail::failed(e.to_string()))?;
    if let Some(listed) = listed {
        return Ok(listed);
    }
    if let Some(home) = ctx.home.clone() {
        let found = eykt::clock::blocking(move |b| nested_worktree(b, &home, &given))
            .await
            .map_err(|e| Fail::failed(e.to_string()))?;
        if let Some((main, worktree)) = found
            && indexed(ctx, main).await?
        {
            return Ok(worktree);
        }
    }
    Err(arg_err("worktree", WORKTREE_RULE).into())
}

/// The checkout that the `worktree` argument W names for CTX, judged and refused as every `code` question judges it.
pub async fn checkout_of_worktree(ctx: &SearchCtx, w: &str) -> villa::Result<PathBuf> {
    worktree_ok(&Some(w.to_owned())).map_err(|e| villa::Error::invalid(e.to_string()))?;
    view_root(ctx, Some(w))
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))
}

/// The most near names that a refusal gives: a repository can have hundreds of worktrees.
const NEAR: usize = 5;

/// The checkout that NAME names: the main checkout or a worktree of CTX's repository and, where CTX has a home, of each
/// project the hub indexes inside it. Read from git's files at each call (no git process, nothing is remembered). None
/// or more than one of that name: refused, never a guess. What the found folder may be read for is the caller's question.
pub(super) async fn by_name(ctx: &SearchCtx, name: &str) -> Result<PathBuf, Fail> {
    let mut roots = vec![ctx.root.clone()];
    if ctx.home.is_some() {
        let list = ctx.backend.call("search/list", json!({})).await?;
        roots.extend(
            list["roots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["root"].as_str().map(PathBuf::from)),
        );
    }
    let home = ctx.home.clone();
    let all = eykt::clock::blocking(move |b| {
        let home = home.and_then(|h| eitri::fs::canonicalize(b, h).ok());
        let mut all = BTreeSet::new();
        for (i, root) in roots.iter().enumerate() {
            let Some(found) = place(b, root) else {
                continue;
            };
            // the first root is the session's own; another counts only inside its home
            if i > 0 && !home.as_ref().is_some_and(|h| found.main.starts_with(h)) {
                continue;
            }
            let trees = crate::agents_kit::hook::worktrees_of(b, &found.main);
            all.extend(
                std::iter::once(found.main)
                    .chain(trees)
                    .filter_map(|p| eitri::fs::canonicalize(b, p).ok()),
            );
        }
        all
    })
    .await
    .map_err(|e| Fail::failed(e.to_string()))?;
    one_of(&all, name).map_err(|why| arg_err("worktree", &why).into())
}

/// The name of the checkout at P.
fn name_of(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// The one of ALL that is named NAME, or why none is taken.
pub(super) fn one_of(all: &BTreeSet<PathBuf>, name: &str) -> Result<PathBuf, String> {
    let found: Vec<&PathBuf> = all.iter().filter(|p| name_of(p) == name).collect();
    match found[..] {
        [one] => Ok(one.clone()),
        [] => {
            let mut names: Vec<&str> = all.iter().map(|p| name_of(p)).collect();
            names.sort_by_cached_key(|n| {
                (
                    !(n.contains(name) || name.contains(n)),
                    distance(n, name),
                    n.to_string(),
                )
            });
            names.dedup();
            names.truncate(NEAR);
            Err(format!(
                "no checkout is named {name}. Near: {} ({} checkouts). Pass one of these names or an absolute path",
                names.join(", "),
                all.len()
            ))
        }
        _ => Err(format!(
            "{} checkouts are named {name}: {}. Pass the absolute path",
            found.len(),
            found
                .iter()
                .take(NEAR)
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The number of characters to add, drop or change that make A into B.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut left = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let kept = left + usize::from(x != *y);
            left = row[j + 1];
            row[j + 1] = kept.min(left + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_takes_one_checkout_and_a_refusal_names_five() {
        let all: BTreeSet<PathBuf> = [
            "/o/drgnx",
            "/o/drgnx/.claude/worktrees/hrafn",
            "/o/drgnx/.claude/worktrees/mgr",
            "/o",
            "/o/.claude/worktrees/hrafn",
            "/o/w/a",
            "/o/w/b",
            "/o/w/c",
            "/o/w/d",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            one_of(&all, "mgr"),
            Ok(PathBuf::from("/o/drgnx/.claude/worktrees/mgr"))
        );
        let two = one_of(&all, "hrafn").unwrap_err();
        assert!(
            two.starts_with("2 checkouts are named hrafn: /o/.claude/worktrees/hrafn, /o/drgnx/"),
            "{two}"
        );
        let none = one_of(&all, "hraf").unwrap_err();
        assert!(
            none.starts_with("no checkout is named hraf. Near: hrafn, "),
            "{none}"
        );
        assert!(none.contains("(9 checkouts)"), "{none}");
        assert_eq!(
            none.split("Near: ")
                .nth(1)
                .unwrap()
                .split(" (")
                .next()
                .unwrap()
                .split(", ")
                .count(),
            5
        );
    }

    #[test]
    fn the_distance_counts_each_change() {
        assert_eq!(distance("hrafn", "hrafn"), 0);
        assert_eq!(distance("hraf", "hrafn"), 1);
        assert_eq!(distance("mgr", "mr"), 1);
        assert_eq!(distance("", "abc"), 3);
    }
}
