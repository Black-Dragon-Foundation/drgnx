//! The hub's side of the `ui_call` tool (`norn::tools::ui`; docs/develop/ui.md, "The agent API"): an agent's call of the
//! UI's agent API is checked against the matrix for the calling session, then sent to the editor that session is
//! attached to, and the editor's answer is given back.
//!
//! - The matrix rows are `ui.read` (`ui.panes`, `ui.read`, `ui.subscribe`, `ui.poll`, `ui.unsubscribe`) and `ui.run`
//!   (`ui.commands`, `ui.run`). A row that allows the call lets it through with the grants the editor enforces: `*` for
//!   `ui.run` (every command the editor offers for the object), none for a read. A row that does not is the refusal,
//!   or the card the user answers; the call never reaches an editor.
//! - The editor is the one that shows the session's entries (`agents/entries/subscribe`), never another connection. A
//!   session no editor shows is told so.

use std::time::Duration;

use kall::editors::UiAnswer;
use norn::matrix::Who;
use runstav::methods::matrix::Action;
use runstav::methods::ui::{UiCall, check_call};
use serde_json::Value;

use crate::front::Front;
use crate::matrix_gate::ActionCtx;

/// The matrix row that gates the UI command COMMAND.
pub fn action_of(command: &str) -> Option<Action> {
    Some(match command {
        "ui.panes" | "ui.read" | "ui.subscribe" | "ui.poll" | "ui.unsubscribe" => Action::UiRead,
        "ui.commands" | "ui.run" => Action::UiRun,
        _ => return None,
    })
}

/// The grants a call under ACTION carries to the editor: the commands the agent may run. A row that allows running
/// gives every command; a read gives none.
pub fn grants_for(action: Action) -> Vec<String> {
    if action == Action::UiRun {
        vec!["*".to_owned()]
    } else {
        Vec::new()
    }
}

/// The hub's side of session SID's `ui_call` of COMMAND with ARGS, waiting at most WAIT for the editor.
pub async fn call(
    f: &Front,
    sid: &str,
    command: String,
    args: Value,
    wait: Duration,
) -> villa::Result<Value> {
    let (who, base) = crate::debug::agent::who_of(f, sid).await?;
    route(f, sid, &who, base, command, args, wait).await
}

/// [`call`] for a caller whose matrix column and context are known.
pub(crate) async fn route(
    f: &Front,
    sid: &str,
    who: &Who,
    base: ActionCtx,
    command: String,
    args: Value,
    wait: Duration,
) -> villa::Result<Value> {
    let action = action_of(&command)
        .ok_or_else(|| villa::Error::invalid(format!("no UI command `{command}`")))?;
    let facts = crate::manager::call_facts(&command, &args);
    crate::manager::gate_in(f, sid, who, base, action, None, &facts).await?;
    let call = UiCall {
        req: 0,
        agent: sid.to_owned(),
        grants: grants_for(action),
        command,
        args,
    };
    check_call(&call).map_err(|e| villa::Error::invalid(e.message))?;
    match f.editors.ui_call(sid, call, wait).await {
        UiAnswer::NoEditor => Err(villa::Error::unavailable(norn::tools::ui::NO_EDITOR)),
        UiAnswer::TimedOut => Err(villa::Error::unavailable(
            "the editor did not answer the UI call in time",
        )),
        UiAnswer::Answered(Ok(v)) => Ok(v),
        UiAnswer::Answered(Err(why)) => Err(villa::Error::refused(why)),
    }
}

#[cfg(test)]
mod tests;
