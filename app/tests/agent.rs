//! The agent API as commands (`ui.panes`, `ui.read`, `ui.commands`, `ui.run`, `ui.subscribe`, `ui.poll`): an agent
//! lists the panes of the running chrome, reads one, follows it, and is refused what it was not granted.
//! test-pattern: the `App` is driven with records and agent commands; the answers are JSON read field by field.

use drgnx::chrome::Mode;
use drgnx::frame::{App, Changed};
use mynd::Grants;
use serde_json::json;
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};

const W: u64 = 7;

fn shown(b: &saman::Blocking) -> App {
    let mut app = App::new(b).unwrap();
    app.add_window(W, (1440, 900), 120);
    let configure = Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: 1440,
            h: 900,
            states: 0,
            serial: 1,
        }),
        W,
        0,
    );
    assert_eq!(app.step(configure).unwrap(), Changed::Redraw);
    app.commit(b).expect("the first frame");
    app.step(Record::new(
        ShellEvent::FrameDone(FrameDoneEv::default()),
        W,
        0,
    ))
    .unwrap();
    app
}

#[test]
fn an_agent_lists_reads_and_follows_the_panes_of_the_chrome() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut app = shown(b);
        app.start_chrome(b, Mode::Overrides(dir.path().join("chrome")))
            .unwrap();
        let grants = Grants::of(&["file.*"]);
        let (panes, _) = app
            .agent_ui("claude-1", &grants, "ui.panes", json!({}))
            .unwrap();
        let panes = panes["panes"].as_array().unwrap().clone();
        assert!(!panes.is_empty(), "the chrome has documents open");
        let pane = panes[0]["pane"].as_u64().unwrap();
        let (read, _) = app
            .agent_ui("claude-1", &grants, "ui.read", json!({ "pane": pane }))
            .unwrap();
        assert!(
            read["text"].is_string() && read["marks"].is_array(),
            "{read}"
        );
        let (sub, _) = app
            .agent_ui("claude-1", &grants, "ui.subscribe", json!({ "pane": pane }))
            .unwrap();
        let (events, _) = app
            .agent_ui("claude-1", &grants, "ui.poll", json!({ "sub": sub["sub"] }))
            .unwrap();
        assert_eq!(events["events"], json!([]), "nothing changed yet");
        // a pane that is not open, and a subscription that is not live, are refused
        assert!(
            app.agent_ui("claude-1", &grants, "ui.read", json!({ "pane": 9999 }))
                .is_err()
        );
        let (gone, _) = app
            .agent_ui(
                "claude-1",
                &grants,
                "ui.unsubscribe",
                json!({ "sub": sub["sub"] }),
            )
            .unwrap();
        assert_eq!(gone["stopped"], json!(true));
        assert!(
            app.agent_ui("claude-1", &grants, "ui.poll", json!({ "sub": sub["sub"] }))
                .is_err()
        );
        // a command that is not granted is refused, whatever the object
        assert!(
            app.agent_ui(
                "claude-1",
                &Grants::default(),
                "ui.run",
                json!({ "command": "file.open", "type": "File", "id": 1 })
            )
            .is_err()
        );
    })
    .unwrap();
}
