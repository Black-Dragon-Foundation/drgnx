//! The merge queue's methods (`queue/list`, `queue/write`; work tracking §5.3): the user's doors to
//! `norn::write::merges`.  The ref watcher ([`crate::refs`]) lands merges; these order, clear and refuse them.

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use norn::write::merges::{self, Merge, MergeState, NewMerge};
use runstav::methods::Empty;
use runstav::methods::queue::{MergeRow, Queue, QueueWrite, QueueWritten};
use runstav::wire::Error;
use urdr::graph::{Class, TxMeta};

/// M as the wire's row.
pub fn row(m: Merge) -> MergeRow {
    let (sha, reason) = match &m.state {
        MergeState::Landed { sha, .. } => (Some(sha.clone()), None),
        MergeState::Refused { reason } => (None, Some(reason.clone())),
        _ => (None, None),
    };
    MergeRow {
        state: m.state.word().to_owned(),
        id: m.id,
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
pub async fn list(f: &dyn Host, _: &Caller, _: Empty) -> Result<Queue, Error> {
    let all = f
        .writer()
        .db
        .read(|c| Ok(merges::list(c)?))
        .await
        .map_err(fail)?;
    Ok(Queue {
        merges: all.into_iter().map(row).collect(),
    })
}

/// `queue/write`, as the user.
pub async fn write(f: &dyn Host, _: &Caller, p: QueueWrite) -> Result<QueueWritten, Error> {
    let user = norn::scope::Caller::user();
    let id = f
        .writer()
        .db
        .write(TxMeta::new("user", Class::User, "queue/write"), move |tx| {
            Ok(match p {
                QueueWrite::Add {
                    branch,
                    head,
                    target,
                    tasks,
                    waits_for,
                } => merges::add(
                    tx,
                    &user,
                    NewMerge {
                        branch,
                        head,
                        target,
                        tasks,
                        waits_for,
                    },
                )?,
                QueueWrite::Order { id, position } => {
                    merges::order(tx, &id, position)?;
                    id
                }
                QueueWrite::Gating { id } => {
                    merges::gating(tx, &id)?;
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
            norn::store::CoordError::Refused(message) => Error {
                code: runstav::wire::ErrorCode::NotAllowed,
                message,
                path: None,
            },
            e => fail(e),
        })?;
    Ok(QueueWritten { id })
}
