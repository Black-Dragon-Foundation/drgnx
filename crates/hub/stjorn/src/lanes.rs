//! What git says of a lane (work tracking §5.5): the paths a branch changed against its base (the overlap forecast's
//! `Now` side, the flake register's "touched"), the uncommitted ones in its worktree, and the refresh the ref watcher
//! runs ([`refresh_all`]: each lane's `head` and `uncommitted` from its worktree).

use crate::records::git_out;
use norn::store::{CoordDb, CoordError};
use norn::write::lanes;
use std::path::Path;
use urdr::graph::{Class, TxMeta};

/// L as the wire's row.
pub fn row(l: lanes::Lane) -> runstav::methods::lanes::LaneRow {
    use norn::lifecycle::lane::State;
    let reason = match &l.state {
        State::Waiting { on } => Some(on.as_str().to_owned()),
        State::Paused { why } => Some(why.as_str().to_owned()),
        State::Closed { why } => Some(why.text()),
        _ => None,
    };
    runstav::methods::lanes::LaneRow {
        reason,
        state: l.state.word().to_owned(),
        id: l.id,
        plan: l.plan,
        name: l.name,
        agent: l.agent,
        branch: l.branch,
        worktree: l.worktree,
        base: l.base,
        head: l.head,
        uncommitted: l.uncommitted,
        owns: l.owns,
        current: l.current,
        next_step: l.next_step,
        last_run: l.last_run,
        waits_for: l.waits_for,
    }
}

/// `lanes/list`.
pub async fn list(
    f: &dyn crate::host::Host,
    _: &crate::dispatch::Caller,
    p: runstav::methods::lanes::LaneList,
) -> Result<runstav::methods::lanes::Lanes, runstav::wire::Error> {
    let all = f
        .writer()
        .db
        .read(move |c| Ok(lanes::list(c, p.plan.as_deref())?))
        .await
        .map_err(crate::coord::fail)?;
    Ok(runstav::methods::lanes::Lanes {
        lanes: all.into_iter().map(row).collect(),
    })
}

/// The paths BRANCH changed against BASE in REPO (`git diff --name-only BASE...BRANCH`); `None` when git cannot say
/// (a removed worktree, a missing ref): no verdict, never an empty change list.
pub fn changed(b: &saman::Blocking, repo: &Path, base: &str, branch: &str) -> Option<Vec<String>> {
    git_out(
        b,
        repo,
        &["diff", "--name-only", &format!("{base}...{branch}")],
    )
    .map(|s| {
        s.lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// The diff BRANCH made to PATH against BASE in REPO (`git diff BASE...BRANCH -- PATH`).
pub fn diff_of(
    b: &saman::Blocking,
    repo: &Path,
    base: &str,
    branch: &str,
    path: &str,
) -> Option<String> {
    git_out(
        b,
        repo,
        &[
            "diff",
            "--unified=0",
            &format!("{base}...{branch}"),
            "--",
            path,
        ],
    )
}

/// The paths with uncommitted changes in the worktree WT (`git status --porcelain`, untracked ones too).
pub fn uncommitted(b: &saman::Blocking, wt: &Path) -> Vec<String> {
    git_out(b, wt, &["status", "--porcelain", "--untracked-files=all"])
        .map(|s| {
            s.lines()
                .filter_map(|l| l.get(3..))
                // a rename names `old -> new`: the new one counts
                .map(|p| {
                    p.rsplit(" -> ")
                        .next()
                        .unwrap_or(p)
                        .trim_matches('"')
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The commit BRANCH points at in REPO.
pub fn head(b: &saman::Blocking, repo: &Path, branch: &str) -> Option<String> {
    git_out(
        b,
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
    .filter(|s| !s.is_empty())
}

/// What the refresh saw of one lane's worktree.
enum Seen {
    /// Its branch's head and the uncommitted count.
    At(Option<String>, u32),
    /// The worktree folder is gone: the lane closes.
    Gone,
}

/// Every open lane's `head` and `uncommitted`, read from its worktree again (a closed lane is never read); a lane whose
/// worktree folder is gone closes (`WorktreeGone`). How many changed.
pub async fn refresh_all(db: &CoordDb) -> villa::Result<usize> {
    let internal = |e: CoordError| villa::Error::internal(e.to_string());
    let all = db.read(|c| Ok(lanes::open(c)?)).await.map_err(internal)?;
    let seen: Vec<(String, Seen)> = crate::clock::blocking(move |b| {
        all.into_iter()
            .map(|(id, worktree, branch)| {
                let wt = Path::new(&worktree);
                let s = if eitri::fs::is_dir(b, &wt) {
                    Seen::At(head(b, wt, &branch), uncommitted(b, wt).len() as u32)
                } else {
                    Seen::Gone
                };
                (id, s)
            })
            .collect()
    })
    .await
    .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
    if seen.is_empty() {
        return Ok(0);
    }
    db.write(TxMeta::new("hub", Class::System, "refs:lanes"), move |tx| {
        let mut n = 0;
        for (id, s) in seen {
            match s {
                Seen::At(h, u) => n += usize::from(lanes::refresh(tx, &id, h.as_deref(), Some(u))?),
                Seen::Gone => {
                    lanes::worktree_gone(tx, &id)?;
                    n += 1;
                }
            }
        }
        Ok(n)
    })
    .await
    .map_err(internal)
}

#[cfg(test)]
mod tests {
    //! test-pattern: git against a temp folder that is no repository.

    /// C5: a worktree git cannot read gives no verdict, never "nothing changed" (which would turn a regression into a
    /// flake).
    #[test]
    fn changed_in_a_removed_worktree_is_unknown() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let gone = dir.path().join("removed-worktree");
            assert_eq!(super::changed(b, &gone, "rel", "task/x"), None);
        })
        .unwrap();
    }
}
