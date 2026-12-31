//! The merge queue's methods (`queue/list`, `queue/write`; work tracking §5.3): the user's doors to
//! `norn::write::merges`.  The ref watcher ([`crate::refs`]) lands merges; these order, clear and refuse them.

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use norn::lifecycle::merge::State as MergeState;
use norn::write::merges::{self, Merge, NewMerge};
use runstav::methods::queue::{MergeRow, Queue, QueueListParams, QueueWrite, QueueWritten};
use runstav::wire::Error;
use urdr::graph::{Class, TxMeta};

/// M as the wire's row.
pub fn row(m: Merge) -> MergeRow {
    let (sha, reason) = match &m.state {
        MergeState::Landed { sha, .. } => (Some(sha.clone()), None),
        MergeState::Refused { why } => (None, Some(why.text())),
        _ => (None, None),
    };
    MergeRow {
        state: m.state.word().to_owned(),
        id: m.id,
        repo: m.repo,
        branch: m.branch,
        head: m.head,
        target: m.target,
        position: m.position,
        tasks: m.tasks,
        waits_for: m.waits_for,
        gate_run: m.gate_run,
        sha,
        reason,
    }
}

/// `queue/list`.
pub async fn list(f: &dyn Host, _: &Caller, p: QueueListParams) -> Result<Queue, Error> {
    let page = f
        .writer()
        .db
        .read(move |c| Ok(merges::page(c, p.cursor.as_deref(), PAGE)?))
        .await
        .map_err(fail)?;
    Ok(Queue {
        merges: page.merges.into_iter().map(row).collect(),
        next: page.next,
    })
}

/// The most merges one `queue/list` answers (the schema's cap).
const PAGE: usize = 256;

fn not_allowed(message: String) -> Error {
    Error::new(runstav::wire::ErrorCode::NotAllowed, message)
}

/// `queue/write`, as the user. An add names a folder of its repository (`repo`), resolved here to the repository's
/// common git dir before the write; its target is checked against that project's `work.integration-branches`. A project
/// whose settings cannot be read queues no merge.
pub async fn write(f: &dyn Host, _: &Caller, p: QueueWrite) -> Result<QueueWritten, Error> {
    let user = norn::scope::Caller::user();
    let (repo, watched) = match &p {
        QueueWrite::Add { repo, .. } => {
            let dir = std::path::PathBuf::from(repo);
            let at = dir.clone();
            let found = crate::clock::blocking(move |b| norn::project::repo_of(b, &at))
                .await
                .map_err(|e| not_allowed(format!("git: {e}")))?
                .map_err(|e| not_allowed(format!("git: {e}")))?;
            let found =
                found.ok_or_else(|| not_allowed(format!("{repo} is not in a git repository")))?;
            let watched = f
                .settings()
                .integration_branches_in(&dir)
                .await
                .map_err(|e| not_allowed(e.to_string()))?;
            (Some(found), watched)
        }
        // only an add has a target to check
        _ => (None, Vec::new()),
    };
    let id = f
        .writer()
        .db
        .write(TxMeta::new("user", Class::User, "queue/write"), move |tx| {
            Ok(match p {
                QueueWrite::Add {
                    repo: _,
                    branch,
                    head,
                    target,
                    tasks,
                    waits_for,
                } => merges::add(
                    tx,
                    &user,
                    NewMerge {
                        repo: repo.unwrap_or_default(),
                        branch,
                        head,
                        target,
                        tasks,
                        waits_for,
                    },
                    &watched,
                )?,
                QueueWrite::Order { id, position } => {
                    merges::order(tx, &id, position)?;
                    id
                }
                QueueWrite::Gating { id, run } => {
                    merges::gating(tx, &id, &run)?;
                    id
                }
                QueueWrite::Ready { id, run } => {
                    merges::ready(tx, &id, &run)?;
                    id
                }
                QueueWrite::Refuse { id, reason } => {
                    merges::refuse(tx, &id, &reason)?;
                    id
                }
            })
        })
        .await
        .map_err(|e| match e {
            // the queue's rules refuse the change (a ready without a green run, a merge queued twice)
            norn::store::CoordError::Refused(message)
            | norn::store::CoordError::Missing(message)
            | norn::store::CoordError::Conflict(message) => not_allowed(message),
            e => fail(e),
        })?;
    Ok(QueueWritten { id })
}
