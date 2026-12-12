//! The UI tool, `ui_call` (docs/develop/ui.md, "The agent API"): an agent sees the editor's UI as the user does, as
//! typed objects and their commands. One tool carries the whole API, so the list every agent has grows by one schema
//! (the `tools_schema.rs` budgets): `command` names one of `ui.panes`, `ui.read`, `ui.commands`, `ui.run`,
//! `ui.subscribe`, `ui.poll` and `ui.unsubscribe`, `args` are that command's arguments.
//!
//! The hub sends the call to the editor that owns the panes (`ui-call`, answered by `ui/answered`) and gives the answer
//! back. The grants that go with it are the commands the agent may run; the matrix names none yet, so an agent reads
//! and follows panes and runs nothing until it does. With no editor, or no answer in time, the tool says so.

use std::time::Duration;

use mimir::BoxFuture;
use runstav::methods::ui::{UiCall, check_call};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::tracker::{Answer, RichTool, caller_of, rich};
use super::{Coord, Ctx, Identity};

/// How long `ui_call` waits for the editor's `ui/answered`.
pub const UI_WAIT: Duration = Duration::from_secs(5);

/// This file's tools.
pub fn tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    vec![rich(UiCallTool)]
}

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// ui.panes, ui.read, ui.commands, ui.run, ui.subscribe, ui.poll or ui.unsubscribe
    command: String,
    /// That command's arguments, an object
    args: Option<Value>,
}

struct UiCallTool;

impl RichTool for UiCallTool {
    type Args = Args;
    const NAME: &'static str = "ui_call";
    const DESCRIPTION: &'static str = "Read the editor's open panes as typed objects, list an object's commands, run one, follow a pane. command ui.panes lists the panes";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: Args,
    ) -> BoxFuture<'a, Result<Answer, String>> {
        Box::pin(ui_call(coord, who, args))
    }
}

async fn ui_call(coord: &Coord, who: &Identity, a: Args) -> Result<Answer, String> {
    who.me()?;
    let caller = caller_of(coord, who, false).await?;
    let call = UiCall {
        req: 0,
        agent: caller.actor.clone(),
        grants: Vec::new(),
        command: a.command,
        args: a.args.unwrap_or_else(|| json!({})),
    };
    check_call(&call).map_err(|e| e.message)?;
    if !call.args.is_object() {
        return Err("args: an object".to_string());
    }
    match coord.hub().ui_call(call, UI_WAIT).await {
        None => Ok(Answer {
            text: "no editor answered: the UI is not open, or it did not reply in time".into(),
            structured: json!({ "editor": false }),
            links: Vec::new(),
        }),
        Some(Ok(v)) => Ok(Answer {
            text: v.to_string(),
            structured: v,
            links: Vec::new(),
        }),
        Some(Err(why)) => Err(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_is_one_name_and_its_schema_is_small() {
        let list = tools();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name(), "ui_call");
        let schema = list[0].input_schema().to_string();
        assert!(schema.len() < 700, "{} bytes: {schema}", schema.len());
    }
}
