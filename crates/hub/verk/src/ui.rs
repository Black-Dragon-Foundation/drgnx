//! The UI tool, `ui_call` (docs/develop/ui.md, "The agent API"): an agent sees the editor's UI as the user does, as
//! typed objects and their commands. One tool carries the whole API, so the list every agent has grows by one schema
//! (the `tools_schema.rs` budgets): `command` names one of `ui.panes`, `ui.read`, `ui.commands`, `ui.run`,
//! `ui.subscribe`, `ui.poll` and `ui.unsubscribe`, `args` are that command's arguments.
//!
//! The hub's side (`holl::ui_agent`) checks the call against the matrix's `ui.read` and `ui.run` rows for the
//! calling session, sends it to the editor that session is attached to (`ui-call`, answered by `ui/answered`) and gives
//! the answer back. A session no editor is attached to is told so; a call the matrix does not allow is refused with the
//! matrix's reason, or waits on its card.

use std::time::Duration;

use mimir::{BoxFuture, Fail};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::tracker::{Answer, RichTool, rich};
use super::{Coord, Ctx, Identity};

/// How long `ui_call` waits for the editor's `ui/answered`.
pub const UI_WAIT: Duration = Duration::from_secs(5);
/// What the tool says when no editor is attached to the session.
pub const NO_EDITOR: &str = "no editor is attached to this session: the UI cannot be reached";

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
    ) -> BoxFuture<'a, Result<Answer, Fail>> {
        Box::pin(ui_call(coord, who, args))
    }
}

async fn ui_call(coord: &Coord, who: &Identity, a: Args) -> Result<Answer, Fail> {
    // a session by its sid, a bound outside agent by its `ext:` id
    let sid = super::plan::actor(who, "ui_call")?;
    let args = a.args.unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err(Fail::args("args: an object"));
    }
    let v = coord.hub().ui_call(sid, a.command, args, UI_WAIT).await?;
    Ok(Answer {
        text: v.to_string(),
        structured: v,
        links: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hub, SessionRow};
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_tool_is_one_name_and_its_schema_is_small() {
        let list = tools();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name(), "ui_call");
        let schema = list[0].input_schema().to_string();
        assert!(schema.len() < 700, "{} bytes: {schema}", schema.len());
    }

    /// A hub that keeps each UI call it gets.
    #[derive(Default)]
    struct Calls(Mutex<Vec<(String, String, Value)>>);
    impl Hub for Calls {
        fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
        fn ui_call(
            &self,
            sid: &str,
            command: String,
            args: Value,
            _wait: Duration,
        ) -> BoxFuture<'_, Result<Value, Fail>> {
            saman::lock(&self.0).push((sid.to_owned(), command, args));
            Box::pin(async { Ok(json!({ "panes": [] })) })
        }
    }

    /// The tool reaches the hub as the calling session, with its command and arguments; arguments that are not an
    /// object never reach it.
    #[test]
    fn the_tool_reaches_the_hub_as_its_session() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = Arc::new(Calls::default());
            let coord = Coord::new(
                norn::scope::testkit::coord_at(dir.path().join("work.db")).await,
                hub.clone(),
            );
            let who = Identity::Session {
                agent: "ada".into(),
                sid: "s1".into(),
                profile: None,
                job: None,
                task: None,
                home: dir.path().to_path_buf(),
            };
            let ok = ui_call(
                &coord,
                &who,
                Args {
                    command: "ui.panes".into(),
                    args: None,
                },
            )
            .await
            .unwrap();
            assert_eq!(ok.structured, json!({ "panes": [] }));
            assert_eq!(
                *saman::lock(&hub.0),
                vec![("s1".to_owned(), "ui.panes".to_owned(), json!({}))]
            );
            let bad = ui_call(
                &coord,
                &who,
                Args {
                    command: "ui.read".into(),
                    args: Some(json!([1])),
                },
            )
            .await;
            assert_eq!(
                bad.err().map(|e| e.to_string()).as_deref(),
                Some("args: an object")
            );
            assert_eq!(saman::lock(&hub.0).len(), 1);
            // no identity: nothing reaches the hub
            let none = ui_call(
                &coord,
                &Identity::None,
                Args {
                    command: "ui.panes".into(),
                    args: None,
                },
            )
            .await;
            assert!(none.is_err());
            assert_eq!(saman::lock(&hub.0).len(), 1);
        })
    }
}
