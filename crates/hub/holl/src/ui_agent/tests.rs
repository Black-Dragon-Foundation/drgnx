//! The hub's side of `ui_call` against a real front and its matrix: a session the matrix allows has its call reach the
//! editor it is attached to, with the grants; one it does not is refused (or asked) and no editor hears of it; two
//! editors get their own sessions' calls; a session no editor shows is told so.
//! test-pattern: a front with a preset, editors as outboxes, the call raced against the editor's answer.

use super::*;
use crate::dispatch::Caller;
use kall::Outbox;
use norn::matrix::Role;
use norn::store::CoordDb;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

/// A front whose work.db writer publishes on the front's bus, as the hub's does, and is open.
async fn front(dir: &Path) -> Front {
    let bus = straumr::Bus::new(straumr::Limits::default());
    let (path, b2) = (dir.join("work.db"), bus.clone());
    let coord = crate::clock::blocking(move |b| {
        CoordDb::spawn_with(
            b,
            path,
            urdr::graph::WriterOpts {
                bus: Some(b2),
                ..urdr::graph::WriterOpts::default()
            },
        )
    })
    .await
    .unwrap();
    let f = Front::with_graph(
        runstav::proof::Cap::generate().unwrap(),
        dir.join("hub-x.sock"),
        crate::store::WorkDb::spawn(dir.join("work.db")).unwrap(),
        coord,
        None,
        bus,
        saman::tree::Tree::strict("test-front", saman::tree::Mode::InOrder),
    );
    f.start_owners();
    let user = Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    };
    f.writer
        .write(&user, "coord/open", |_| Ok(()))
        .await
        .unwrap();
    f
}

async fn preset(f: &Front, name: &str) {
    f.settings
        .set_overrides(
            None,
            vec![crate::settings::overrides::Override {
                name: "agents.matrix".into(),
                value: json!({"preset": name}),
                source: "test".into(),
            }],
        )
        .await
        .unwrap();
}

fn worker() -> Who {
    Who {
        role: Some(Role::Worker),
        ..Who::default()
    }
}

/// An editor on connection CONN, showing the entries of the sessions SHOWS.
fn editor(f: &Front, conn: u64, shows: &[&str]) -> Arc<Outbox> {
    let out = Arc::new(Outbox::new(conn));
    f.editors.subscribe(conn, out.clone());
    for s in shows {
        f.editors.subscribe_entries(s, conn);
    }
    out
}

/// The `ui-call` events OUT has been sent so far.
fn calls(out: &Outbox) -> Vec<Value> {
    out.take_lines()
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["event"] == "ui-call")
        .map(|l| l["data"].clone())
        .collect()
}

/// SID's call of COMMAND, with the editor on connection CONN (whose outbox is OUT) answering what it gets with ANSWER,
/// and what the call came to together with the call the editor saw.
async fn call_answered(
    f: &Front,
    sid: &str,
    command: &str,
    conn: u64,
    out: &Outbox,
    answer: Value,
) -> (villa::Result<Value>, Option<Value>) {
    let who = worker();
    let over = std::cell::Cell::new(false);
    let ask = async {
        let r = route(
            f,
            sid,
            &who,
            ActionCtx::default(),
            command.to_owned(),
            json!({}),
            Duration::from_secs(10),
        )
        .await;
        over.set(true);
        r
    };
    // the gate reads the settings on other threads, so the call reaches the editor after some real time: poll until the
    // call is there or the ask is over (a refused call never arrives)
    let editor = async {
        while !over.get() {
            if let Some(c) = calls(out).into_iter().next() {
                f.editors
                    .ui_answered(conn, c["req"].as_u64().unwrap(), Ok(answer.clone()));
                return Some(c);
            }
            stund::sleep(Duration::from_millis(5)).await;
        }
        None
    };
    tokio::join!(ask, editor)
}

#[test]
fn each_command_is_gated_by_its_row() {
    for c in [
        "ui.panes",
        "ui.read",
        "ui.subscribe",
        "ui.poll",
        "ui.unsubscribe",
    ] {
        assert_eq!(action_of(c), Some(Action::UiRead), "{c}");
        assert!(grants_for(Action::UiRead).is_empty());
    }
    for c in ["ui.commands", "ui.run"] {
        assert_eq!(action_of(c), Some(Action::UiRun), "{c}");
    }
    assert_eq!(grants_for(Action::UiRun), ["*"]);
    assert_eq!(action_of("ui.show"), None);
    assert_eq!(action_of("file.open"), None);
}

#[test]
fn a_granted_agent_runs_a_ui_command_and_an_ungranted_one_is_refused() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        let out = editor(&f, 1, &["s1"]);
        // Autonomous allows a worker to run: the editor gets the call with every command granted, and its answer
        // comes back
        preset(&f, "autonomous").await;
        let (got, seen) =
            call_answered(&f, "s1", "ui.run", 1, &out, json!({"ran": "file.open"})).await;
        assert_eq!(got.unwrap(), json!({"ran": "file.open", "editor": 1}));
        let seen = seen.expect("the editor got the call");
        assert_eq!(seen["agent"], "s1");
        assert_eq!(seen["command"], "ui.run");
        assert_eq!(seen["grants"], json!(["*"]));
        // a read carries no grant
        let (got, seen) = call_answered(&f, "s1", "ui.panes", 1, &out, json!({"panes": []})).await;
        assert_eq!(got.unwrap(), json!({"panes": [], "editor": 1}));
        assert_eq!(seen.unwrap()["grants"], json!([]));
        // Cautious never lets a worker run: the typed refusal, and the editor hears nothing
        preset(&f, "cautious").await;
        let (got, seen) = call_answered(&f, "s1", "ui.run", 1, &out, json!({})).await;
        let e = got.unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        assert!(seen.is_none(), "the editor heard of a refused call");
        // Balanced asks: a card, not an answer, and the editor hears nothing
        preset(&f, "balanced").await;
        let (got, seen) = call_answered(&f, "s1", "ui.run", 1, &out, json!({})).await;
        let e = got.unwrap_err();
        assert!(e.message().contains("needs the user's yes"), "{e}");
        assert!(
            seen.is_none(),
            "the editor heard of a call that waits on a card"
        );
        f.end_now().await;
    })
}

#[test]
fn a_call_goes_to_the_editor_its_session_is_attached_to() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        preset(&f, "autonomous").await;
        // two editors: the older one shows s1, the newer one shows s2
        let (older, newer) = (editor(&f, 1, &["s1"]), editor(&f, 2, &["s2"]));
        let (got, seen) =
            call_answered(&f, "s2", "ui.panes", 2, &newer, json!({"panes": ["n"]})).await;
        assert_eq!(got.unwrap(), json!({"panes": ["n"], "editor": 2}));
        assert_eq!(seen.unwrap()["agent"], "s2");
        assert!(
            calls(&older).is_empty(),
            "the older editor heard of the newer one's session"
        );
        let (got, seen) =
            call_answered(&f, "s1", "ui.panes", 1, &older, json!({"panes": ["o"]})).await;
        assert_eq!(got.unwrap(), json!({"panes": ["o"], "editor": 1}));
        assert_eq!(seen.unwrap()["agent"], "s1");
        assert!(calls(&newer).is_empty());
        // a session no editor shows has no editor, though two are connected
        let e = route(
            &f,
            "s3",
            &worker(),
            ActionCtx::default(),
            "ui.panes".into(),
            json!({}),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
        assert!(e.message().contains("no editor is attached"), "{e}");
        assert!(calls(&older).is_empty() && calls(&newer).is_empty());
        f.end_now().await;
    })
}
