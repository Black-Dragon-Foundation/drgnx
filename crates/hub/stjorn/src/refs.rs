//! The ref watcher (work tracking §5.3; `docs/develop/records.md`, "The merge queue"): when a repository's refs move
//! (Hrafn's `WatchEvent::Git`, or `WatchEvent::Ref` for an integration branch the project's watcher watches by its
//! ref, so a merge made in a worktree the hub does not watch counts too), the lanes' heads are read again
//! (`crate::lanes`) and each open merge of the queue (`norn::write::merges`) into one of the integration
//! branches (`work.integration-branches`) is checked:
//! - its head in the target (`git merge-base --is-ancestor HEAD TARGET`): the merge lands at the target's head, and the
//!   waits on the tasks it carries clear;
//! - its branch moved: the merge takes the new head (a `gating` or `ready` one goes back to `queued`).
//!
//! A landed merge whose head is no longer in its target (the branch was reset) stays landed: the watcher leaves a
//! `rule` note on it, once, and lands nothing again.  A target outside the integration branches is never checked.

use crate::records::git_out;
use norn::store::{CoordDb, CoordError};
use norn::write::merges::{self, MergeState};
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
    // the lanes' heads and uncommitted counts follow their worktrees
    if let Err(e) = crate::lanes::refresh_all(db).await {
        tracing::warn!("refs: the lanes were not refreshed: {e}");
    }
    let queue = db.read(|c| Ok(merges::list(c)?)).await.map_err(internal)?;
    let (repo, branches) = (repo.to_path_buf(), branches.to_vec());
    let acts = crate::clock::blocking(move || acts(&repo, &branches, &queue))
        .await
        .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
    if acts.is_empty() {
        return Ok(Vec::new());
    }
    let at = crate::clock::wall_secs() as u64;
    db.write(TxMeta::new("hub", Class::System, "refs"), move |tx| {
        let mut landed = Vec::new();
        for a in acts {
            match a {
                Act::Land(l) => {
                    merges::land(tx, &l.merge, &l.sha, at)?;
                    landed.push(l);
                }
                Act::Head { merge, head } => merges::set_head(tx, &merge, &head)?,
                Act::Warn { merge, target } => warn(tx, &merge, &target)?,
            }
        }
        Ok(landed)
    })
    .await
    .map_err(internal)
}

/// The ref watcher of the repository REPO (a project's main checkout): RX is a reader of its project's watcher
/// (`Project::tap`); each second in which a git event (or an overflow) came, [`on_git_event`] runs with the
/// `work.integration-branches` of SETTINGS.  Once per repository; it ends with the hub.
pub fn watch(
    repo: std::path::PathBuf,
    rx: std::sync::mpsc::Receiver<hrafn::WatchEvent>,
    db: CoordDb,
    settings: std::sync::Arc<hattr::Settings>,
) {
    static WATCHED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
    {
        let mut w = saman::lock(&WATCHED);
        if w.contains(&repo) {
            return;
        }
        w.push(repo.clone());
    }
    let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
    crate::clock::spawn("refs:watch", async move {
        loop {
            let r = rx.clone();
            let moved = crate::clock::blocking(move || {
                // every waiting event is drained, so one second's burst is one look
                let mut moved = false;
                for e in saman::lock(&r).try_iter() {
                    moved |= matches!(
                        e,
                        hrafn::WatchEvent::Git { .. }
                            | hrafn::WatchEvent::Ref { .. }
                            | hrafn::WatchEvent::Overflow
                    );
                }
                moved
            })
            .await
            .unwrap_or(false);
            if moved {
                let branches = settings.values_for(None).work_integration_branches;
                match on_git_event(&db, &repo, &branches).await {
                    Ok(l) if !l.is_empty() => {
                        tracing::info!(repo = %repo.display(), "refs: {} merges landed", l.len())
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(repo = %repo.display(), "refs: {e}"),
                }
            }
            crate::clock::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
}

/// What the watcher does to one merge.
enum Act {
    Land(Landed),
    Head { merge: String, head: String },
    Warn { merge: String, target: String },
}

/// Whether commit A is in B's history in REPO.
fn in_history(repo: &Path, a: &str, b: &str) -> bool {
    git_out(repo, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// The commit the branch NAME points at in REPO, if it is one.
fn head_of(repo: &Path, name: &str) -> Option<String> {
    git_out(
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

/// What the refs of REPO mean for each merge of QUEUE into one of BRANCHES.
fn acts(repo: &Path, branches: &[String], queue: &[merges::Merge]) -> Vec<Act> {
    let mut out = Vec::new();
    for m in queue.iter().filter(|m| branches.contains(&m.target)) {
        let Some(target) = head_of(repo, &m.target) else {
            continue;
        };
        match &m.state {
            s if s.open() => {
                if in_history(repo, &m.head, &target) {
                    out.push(Act::Land(Landed {
                        merge: m.id.clone(),
                        target: m.target.clone(),
                        sha: target,
                        tasks: m.tasks.clone(),
                    }));
                } else if let Some(h) = head_of(repo, &m.branch)
                    && h != m.head
                {
                    out.push(Act::Head {
                        merge: m.id.clone(),
                        head: h,
                    });
                }
            }
            MergeState::Landed { .. } => {
                let known =
                    git_out(repo, &["cat-file", "-e", &format!("{}^{{commit}}", m.head)]).is_some();
                if known && !in_history(repo, &m.head, &target) {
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
