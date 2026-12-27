//! The one judgement of an answer: what the user's deny list keeps out of it ([`norn::kept`]). Every tool here answers
//! an agent, so each call runs [`judged`]: a body that reads records takes [`of_answer`] (the store's readers, such as
//! [`super::tracker::Look`], cannot be made without it), and the answer says at its end how many records it lacks.

use std::future::Future;
use std::sync::{Arc, OnceLock};

use mimir::Fail;
use norn::kept::KeptOut;

use super::Coord;

tokio::task_local! {
    static ANSWER: OnceLock<Arc<KeptOut>>;
}

async fn judge(coord: &Coord) -> Result<Arc<KeptOut>, Fail> {
    // the graph store and its list are wired at the hub's start, before a tool is served; with no store there are no
    // records to read either
    let Some(graph) = coord.graph() else {
        return Ok(Arc::new(KeptOut::nothing()));
    };
    norn::kept::kept_out(coord.db(), &graph.deny)
        .await
        .map(Arc::new)
        .map_err(|e| Fail::failed(format!("the deny list could not be asked: {e}")))
}

/// What is kept out of the answer in the making: judged once for the call, at the first record that it reads.
pub(crate) async fn of_answer(coord: &Coord) -> Result<Arc<KeptOut>, Fail> {
    if let Ok(Some(kept)) = ANSWER.try_with(|cell| cell.get().cloned()) {
        return Ok(kept);
    }
    let kept = judge(coord).await?;
    // outside a [`judged`] call there is nothing to remember it in
    Ok(ANSWER
        .try_with(|cell| cell.get_or_init(|| kept.clone()).clone())
        .unwrap_or(kept))
}

/// CALL's result, with the line that says how many records its answer lacks (none when it lacks none).
pub(crate) async fn judged<T>(call: impl Future<Output = T>) -> (T, Option<String>) {
    ANSWER
        .scope(OnceLock::new(), async {
            let out = call.await;
            let note = ANSWER.with(|cell| cell.get().and_then(|k| k.note()));
            (out, note)
        })
        .await
}

#[cfg(test)]
mod tests;
