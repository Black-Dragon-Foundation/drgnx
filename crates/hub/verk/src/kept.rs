//! The one judgement of an answer: what the user's deny list keeps out of it ([`norn::kept`]). Every tool here answers
//! an agent, so each call runs [`judged`]: a body that reads records takes [`of_answer`] (the store's readers, such as
//! [`super::tracker::Look`], cannot be made without it), and the answer says at its end how many records it lacks.

use std::future::Future;
use std::sync::{Arc, OnceLock};

use mimir::Fail;
use norn::deny::SharedDeny;
use norn::kept::KeptOut;

use super::Coord;

/// The judge of one call, with the list that it judges with: the door and its generation.
struct Judge {
    kept: Arc<KeptOut>,
    list: Option<(SharedDeny, u64)>,
}

tokio::task_local! {
    static ANSWER: OnceLock<Judge>;
}

async fn judge(coord: &Coord) -> Result<Judge, Fail> {
    // the graph store and its list are wired at the hub's start, before a tool is served; with no store there are no
    // records to read either
    let Some(graph) = coord.graph() else {
        return Ok(Judge {
            kept: Arc::new(KeptOut::nothing()),
            list: None,
        });
    };
    let generation = graph.deny.number();
    let kept = norn::kept::kept_out(coord.db(), &graph.deny)
        .await
        .map_err(|e| Fail::failed(format!("the deny list could not be asked: {e}")))?;
    Ok(Judge {
        kept: Arc::new(kept),
        list: Some((graph.deny.clone(), generation)),
    })
}

/// What is kept out of the answer in the making: judged once for the call, at the first record that it reads.
pub(crate) async fn of_answer(coord: &Coord) -> Result<Arc<KeptOut>, Fail> {
    if let Ok(Some(kept)) = ANSWER.try_with(|cell| cell.get().map(|j| j.kept.clone())) {
        return Ok(kept);
    }
    let judge = judge(coord).await?;
    let kept = judge.kept.clone();
    // outside a [`judged`] call there is nothing to remember it in
    Ok(ANSWER
        .try_with(|cell| cell.get_or_init(|| judge).kept.clone())
        .unwrap_or(kept))
}

/// MOVED as the caller of the tool NAME hears it: a tool that writes has written, whatever became of its answer.
pub(crate) fn said_of_writer(mut moved: Fail, name: &str) -> Fail {
    let writes = super::table::row_of(name).is_some_and(|r| r.writes != super::table::Writes::None);
    if writes {
        moved.message = format!(
            "{}; what this call wrote stays written: read it before you send the call again",
            moved.message
        );
    }
    moved
}

/// Before a read is marked as made: an error when the list moved since the call's judgement, so that the answer will
/// not leave and nothing may count as shown.
pub(crate) async fn stands() -> Result<(), Fail> {
    if let Ok(Some((deny, generation))) =
        ANSWER.try_with(|cell| cell.get().and_then(|j| j.list.clone()))
        && deny.moved_since(generation).await
    {
        return Err(Fail::retry(norn::deny::LIST_MOVED));
    }
    Ok(())
}

/// CALL's result, with the line that says how many records its answer lacks (none when it lacks none). The list is
/// asked again before the answer leaves: under another list the answer does not leave.
pub(crate) async fn judged<T>(call: impl Future<Output = T>) -> Result<(T, Option<String>), Fail> {
    ANSWER
        .scope(OnceLock::new(), async {
            let out = call.await;
            let note = ANSWER.with(|cell| cell.get().and_then(|j| j.kept.note()));
            if let Some((deny, generation)) =
                ANSWER.with(|cell| cell.get().and_then(|j| j.list.clone()))
                && deny.moved_since(generation).await
            {
                return Err(Fail::retry(norn::deny::LIST_MOVED));
            }
            Ok((out, note))
        })
        .await
}

#[cfg(test)]
mod tests;
