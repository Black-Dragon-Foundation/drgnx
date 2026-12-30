//! `review/*` and `undo/*` (`docs/develop/review.md`): the review of an agent's changes and the undo of them, over the
//! operation list ([`crate::ops`]).

mod act;
pub(crate) mod intent;
mod run;
mod show;
pub mod tell;

use crate::host::Host;
use runstav::methods::Params;
use runstav::wire::{Error, ErrorCode};
use serde::Serialize;
use serde_json::Value;

#[cfg(test)]
mod tests;

pub use crate::host::Shown;

/// Whether each of PATHS of CHECKOUT is private now; one that cannot be told is.
pub(crate) async fn private(
    front: &dyn Shown,
    checkout: &std::path::Path,
    paths: &[String],
) -> villa::Result<Vec<bool>> {
    use runstav::methods::files::Privacy;
    let full = paths.iter().map(|p| checkout.join(p)).collect();
    let said = front.privacy(full).await?;
    Ok((0..paths.len())
        .map(|i| !matches!(said.get(i), Some(Privacy::Normal) | Some(Privacy::Ignored)))
        .collect())
}

fn value<T: Serialize>(t: T) -> villa::Result<Value> {
    serde_json::to_value(t).map_err(|e| villa::Error::internal(format!("an answer: {e}")))
}

/// One call of the review or the undo.
pub async fn serve(front: &dyn Host, params: Params) -> Result<Value, Error> {
    answer(front, params)
        .await
        .map_err(|e| Error::new(ErrorCode::Internal, e.message()))
}

async fn answer(front: &dyn Host, params: Params) -> villa::Result<Value> {
    let ops = front.operations().await?;
    match params {
        Params::ReviewFilesOf(p) => value(show::files(&ops, front, &p).await?),
        Params::ReviewFile(p) => value(show::file(&ops, front, &p).await?),
        Params::ReviewKeep(p) => value(act::keep(&ops, &p).await?),
        Params::ReviewUnkeep(p) => value(act::unkeep(&ops, p.keep).await?),
        Params::ReviewUndo(p) => value(act::undo(&ops, front, p).await?),
        Params::ReviewTakeBack(p) => {
            value(act::take_back(&ops, front, p.operation, &p.also).await?)
        }
        Params::ReviewKeptTexts(p) => value(show::kept_texts(&ops, p.path).await?),
        Params::ReviewKeptText(p) => value(show::kept_text(&ops, front, p.id).await?),
        Params::UndoCard(p) => value(show::card(&ops, front, &p).await?),
        Params::UndoStart(p) => value(run::start(&ops, front, p).await?),
        Params::UndoStop(p) => value(run::stop(&ops, front, p.operation).await?),
        Params::UndoContinue(p) => value(run::resume(&ops, front, p.operation).await?),
        Params::UndoState(p) => value(run::state(&ops, front, p.operation).await?),
        Params::UndoRunsOf(_) => value(run::runs(&ops, front).await?),
        Params::UndoSeen(p) => value(run::seen(&ops, p.operation).await?),
        Params::UndoTurns(p) => value(run::turns(&ops, p.session.as_str()).await?),
        Params::UndoTold(p) => value(tell::telling(&ops, front, p.session.as_str()).await?),
        Params::UndoUntell(p) => value(tell::untell(&ops, p.session.as_str(), p.entries).await?),
        _ => Err(villa::Error::internal("not a call of the review")),
    }
}
