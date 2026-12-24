//! The ref watcher (work tracking §5.3; `docs/develop/records.md`, "The merge queue"): when a repository's refs move
//! (Hrafn's `WatchEvent::Git`, or `WatchEvent::Ref` for an integration branch the project's watcher watches by its
//! ref, so a merge made in a worktree the hub does not watch counts too), the lanes' heads are read again
//! (`crate::lanes`) and each open merge of the queue (`norn::write::merges`) of this repository (its common git dir;
//! a merge of another repository with the same branch name is never touched) is checked:
//! - its target no longer one of the integration branches (`work.integration-branches`): it could never land, so it is
//!   refused (`TargetNotWatched`);
//! - its head in the target (`git merge-base --is-ancestor HEAD TARGET`): the merge lands at the target's head, and the
//!   waits on it and on the tasks it carries clear;
//! - its branch gone (and not landed): refused (`BranchGone`);
//! - its branch moved: the merge takes the new head (a `gating` or `ready` one goes back to `queued`).
//!
//! A landed merge whose landing commit is no longer in its target (the branch was reset) stays landed: the watcher
//! leaves a `rule` note on it, once, and lands nothing again.  The same write ends the gating and ready merges past
//! their bound (`norn::lifecycle::merge::on_start`, the hub's timer too).

use crate::records::git_out;
use norn::lifecycle::merge::{self as lifecycle, RefuseWhy, State as MergeState};
use norn::store::{CoordDb, CoordError};
use norn::write::merges;
use std::path::Path;
use urdr::graph::entity;
use urdr::graph::{Class, TxMeta};

/// One merge that landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    pub merge: String,
    pub target: String,
    /// The target's head when the merge was seen in it.
    pub sha: String,
    /// The tasks the merge carries.
    pub tasks: Vec<String>,
}

/// The refs of REPO moved: land each open merge into one of BRANCHES whose head is in its target, and move the others
/// to their branch's head.  What landed.
pub async fn on_git_event(
    db: &CoordDb,
    repo: &Path,
    branches: &[String],
) -> villa::Result<Vec<Landed>> {
    let internal = |e: CoordError| villa::Error::internal(e.to_string());
    refresh_lanes(db).await;
    let queue = db.read(|c| Ok(merges::list(c)?)).await.map_err(internal)?;
    let (repo, branches) = (repo.to_path_buf(), branches.to_vec());
    let acts = crate::clock::blocking(move |b| acts(b, &repo, &branches, &queue))
        .await
        .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
    if acts.is_empty() {
        return Ok(Vec::new());
    }
    let at = crate::clock::wall_secs();
    db.write(TxMeta::new("hub", Class::System, "refs"), move |tx| {
        let mut landed = Vec::new();
        for a in acts {
            match a {
                Act::Land(l) => {
                    merges::land(tx, &l.merge, &l.sha, at)?;
                    landed.push(l);
                }
                Act::Head { merge, head } => merges::set_head(tx, &merge, &head)?,
                Act::Refuse { merge, why } => merges::refuse_for(tx, &merge, why)?,
                Act::Warn { merge, target } => warn(tx, &merge, &target)?,
            }
        }
        lifecycle::on_start(tx, at, lifecycle::TIMEOUT_SECS)
            .map_err(urdr::graph::WriteError::from)?;
        Ok(landed)
    })
    .await
    .map_err(internal)
}

/// The lanes' heads and uncommitted counts follow their worktrees.
async fn refresh_lanes(db: &CoordDb) {
    if let Err(e) = crate::lanes::refresh_all(db).await {
        tracing::warn!("refs: the lanes were not refreshed: {e}");
    }
}

/// [`on_git_event`] of REPO with the integration branches that SETTINGS give its project now. When they cannot be read,
/// the answer is an error and no merge moves (judged by other branches, a merge would be refused for good); the lanes
/// follow all the same.
async fn look(
    db: &CoordDb,
    repo: &Path,
    settings: &std::sync::Arc<hattr::Settings>,
) -> villa::Result<Vec<Landed>> {
    match settings.integration_branches_in(repo).await {
        Ok(branches) => on_git_event(db, repo, &branches).await,
        Err(e) => {
            refresh_lanes(db).await;
            Err(e)
        }
    }
}

/// The repositories whose ref watcher runs: one watcher each. The front holds the one the hub has.
#[derive(Default)]
pub struct RefWatches(std::sync::Mutex<Vec<std::path::PathBuf>>);

impl RefWatches {
    /// The ref watcher of the repository REPO (a project's main checkout): RX is a reader of its project's watcher
    /// (`Project::tap`); each second in which a git event (or an overflow) came, [`look`] runs with the project's own
    /// `work.integration-branches` in SETTINGS.  Once per repository; it ends with the hub.
    pub fn watch(
        &self,
        repo: std::path::PathBuf,
        rx: std::sync::mpsc::Receiver<hrafn::WatchEvent>,
        db: CoordDb,
        settings: std::sync::Arc<hattr::Settings>,
    ) {
        {
            let mut w = saman::lock(&self.0);
            if w.contains(&repo) {
                return;
            }
            w.push(repo.clone());
        }
        watch_repo(repo, rx, db, settings);
    }
}

fn watch_repo(
    repo: std::path::PathBuf,
    rx: std::sync::mpsc::Receiver<hrafn::WatchEvent>,
    db: CoordDb,
    settings: std::sync::Arc<hattr::Settings>,
) {
    // The watcher's own events are the wake: one thread owns the blocking read and hands each event on, so the task
    // waits on a channel (parked, never inside a real wait that a barrier would wait out).
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    if let Err(e) = saman::spawn_thread("refs:tap", move |b| {
        while let Ok(ev) = saman::recv(b, &rx) {
            if tx.send(ev).is_err() {
                return;
            }
        }
    }) {
        tracing::warn!(repo = %repo.display(), "refs: the repository runs unwatched: {e}");
        return;
    }
    crate::clock::spawn("refs:watch", async move {
        // a debounce: a burst of ref events is one look, a second after it began
        let mut burst = stund::Schedule::every(
            "a burst of ref events is one look",
            std::time::Duration::from_secs(1),
        );
        loop {
            // the watcher's own event ends the wait: nothing is looked at until one comes
            let Some(first) = events.recv().await else {
                // the watcher ended
                return;
            };
            let is_ref = |e: &hrafn::WatchEvent| {
                matches!(
                    e,
                    hrafn::WatchEvent::Git { .. }
                        | hrafn::WatchEvent::Ref { .. }
                        | hrafn::WatchEvent::Overflow
                )
            };
            if !is_ref(&first) {
                continue;
            }
            burst.next().await;
            // every event that came meanwhile is drained: the burst is one look
            let mut drained = 0usize;
            while events.try_recv().is_ok() {
                drained += 1;
            }
            tracing::trace!(drained, "refs: the burst is one look");
            match look(&db, &repo, &settings).await {
                Ok(l) if !l.is_empty() => {
                    tracing::info!(repo = %repo.display(), "refs: {} merges landed", l.len())
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(repo = %repo.display(), "refs: {e}"),
            }
        }
    });
}

/// What the watcher does to one merge.
enum Act {
    Land(Landed),
    Head { merge: String, head: String },
    Refuse { merge: String, why: RefuseWhy },
    Warn { merge: String, target: String },
}

/// The repository DIR is in ([`norn::project::repo_of`]); `None` outside one or when git cannot say (logged).
pub fn repo_of(b: &saman::Blocking, dir: &Path) -> Option<String> {
    norn::project::repo_of(b, dir).unwrap_or_else(|e| {
        tracing::warn!("refs: the repository of {}: {e}", dir.display());
        None
    })
}

/// Whether commit A is in B's history in REPO.
fn in_history(b2: &saman::Blocking, repo: &Path, a: &str, b: &str) -> bool {
    git_out(b2, repo, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// The commit the branch NAME points at in REPO, if it is one.
fn head_of(b: &saman::Blocking, repo: &Path, name: &str) -> Option<String> {
    git_out(
        b,
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{name}^{{commit}}"),
        ],
    )
    .filter(|s| !s.is_empty())
}

/// What the refs of REPO mean for each merge of QUEUE of this repository, BRANCHES the integration branches. A git
/// that cannot say where a ref is gives no act (never a refusal on a failed read).
fn acts(
    b: &saman::Blocking,
    repo: &Path,
    branches: &[String],
    queue: &[merges::Merge],
) -> Vec<Act> {
    let mut out = Vec::new();
    let Some(this) = repo_of(b, repo) else {
        return out;
    };
    for m in queue.iter().filter(|m| m.repo == this) {
        if m.state.open() && !branches.contains(&m.target) {
            out.push(Act::Refuse {
                merge: m.id.clone(),
                why: RefuseWhy::TargetNotWatched,
            });
            continue;
        }
        let Some(target) = head_of(b, repo, &m.target) else {
            continue;
        };
        match (&m.state, m.head.as_deref()) {
            (s, Some(head)) if s.open() => {
                if in_history(b, repo, head, &target) {
                    out.push(Act::Land(Landed {
                        merge: m.id.clone(),
                        target: m.target.clone(),
                        sha: target,
                        tasks: m.tasks.clone(),
                    }));
                } else if let Some(h) = head_of(b, repo, &m.branch) {
                    if h != head {
                        out.push(Act::Head {
                            merge: m.id.clone(),
                            head: h,
                        });
                    }
                } else if branch_gone(b, repo, &m.branch) {
                    out.push(Act::Refuse {
                        merge: m.id.clone(),
                        why: RefuseWhy::BranchGone,
                    });
                }
            }
            (MergeState::Landed { sha, .. }, _) if branches.contains(&m.target) => {
                let known =
                    git_out(b, repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
                if known && !in_history(b, repo, sha, &target) {
                    out.push(Act::Warn {
                        merge: m.id.clone(),
                        target: m.target.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether git says BRANCH is not a branch of REPO (it answered, and the ref is not there): a failed git is not "gone".
fn branch_gone(b: &saman::Blocking, repo: &Path, branch: &str) -> bool {
    git_out(
        b,
        repo,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
    )
    .is_some_and(|refs| !refs.lines().any(|l| l == format!("refs/heads/{branch}")))
}

/// A `rule` note on merge ID: its head is no longer in TARGET (the branch moved back).  Once.
fn warn(tx: &mut urdr::graph::Tx<'_>, id: &str, target: &str) -> Result<(), CoordError> {
    let Some(e) = entity::by_id(tx.sql(), id)? else {
        return Ok(());
    };
    let said: i64 = tx.sql().query_row(
        "select count(*) from link l join entity n on n.n = l.src where l.dst = ?1 and l.kind = 'about' \
         and l.tx_to = ?2 and n.kind = 'note' and json_extract(n.data, '$.kind') = 'rule' \
         and instr(n.body, 'no longer in') > 0",
        (e.n, urdr::graph::schema::SENTINEL),
        |r| r.get(0),
    )?;
    if said == 0 {
        let text = format!(
            "{id} landed, but its head is no longer in {target} (the branch moved back): it stays landed; queue it \
             again if it must land"
        );
        norn::tracker::ops::add_note(tx, &e, "rule", &text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
