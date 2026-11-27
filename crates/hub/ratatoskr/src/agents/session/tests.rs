//! The session rows that build a hub front or open an edit history: they stay with the hub.

use super::*;
use crate::front::Front;
use runstav::methods::hub::EnvVar;
use runstav::methods::timeline::StepClass;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[test]
fn editor_endpoint_is_dropped() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = Front::new(
            runstav::proof::Cap::generate().unwrap(),
            dir.path().join("hub-x.sock"),
            crate::store::WorkDb::spawn(dir.path().join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(dir.path().join("work.db")),
        );
        let fr = &f;
        let names = move |list: Value| async move {
            fr.settings
                .set_overrides(
                    None,
                    vec![crate::settings::overrides::Override {
                        name: "drgnx-agents-start-env-names".into(),
                        value: list,
                        source: "test".into(),
                    }],
                )
                .await
                .unwrap();
        };
        let vars = |v: Value| -> Vec<EnvVar> { serde_json::from_value(v).unwrap() };
        // listed or not, the endpoint's two names are the hub's: an editor's values are dropped, the rest goes on
        names(json!([
            "PLAYWRIGHT_MCP_CDP_ENDPOINT",
            "DRGNX_BROWSER_CDP",
            "FOO"
        ]))
        .await;
        let env = vars(json!([
            {"name": "PLAYWRIGHT_MCP_CDP_ENDPOINT", "value": "ws://127.0.0.1:1/devtools/browser/x"},
            {"name": "DRGNX_BROWSER_CDP", "value": "ws://elsewhere"},
            {"name": "FOO", "value": "1"}
        ]));
        assert_eq!(
            module_env(&f, Some(env.as_slice())).unwrap(),
            [("FOO".to_string(), "1".to_string())]
        );
        names(json!([])).await;
        let env = vars(json!([{"name": "DRGNX_BROWSER_CDP", "value": "ws://elsewhere"}]));
        assert!(module_env(&f, Some(env.as_slice())).unwrap().is_empty());
    })
}

#[test]
fn an_edit_step_anchors_the_history_record_of_its_write() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let git = |args: &[&str]| {
            assert!(
                crate::proc::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .current_dir(&work)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q", "-b", "main"]);
        crate::fsio::write(work.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let hubs = Arc::new(crate::history::wire::Hubs::default());
        let state = dir.path().join("state");
        let (hub, tree) = hubs.of_tree(&state, &work).unwrap();
        let cause = verdandi::Cause {
            session: Some("a1".into()),
            ..Default::default()
        };
        let made = hub
            .on_agent_write(&tree, "a.txt", b"one\ntwo\n", "a1", cause, 10.5)
            .unwrap();
        let writer = crate::coord::Writer {
            db: norn::store::CoordDb::spawn(dir.path().join("work.db")),
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: work.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: Some(Arc::new(crate::history::wire::Histories {
                hubs: hubs.clone(),
                state,
            })),
        };
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        for (kind, end) in [("edit", 11.0), ("read", 12.0)] {
            tx.send(ClosedStep {
                open: OpenStep {
                    class: StepClass::Tool,
                    start: end - 0.5,
                    tool: Some(format!("{kind} a.txt")),
                    tool_kind: Some(kind.into()),
                    tool_id: None,
                    message_id: None,
                    key: 0,
                    mcp: false,
                    parent_tool: None,
                },
                end,
                turn_id: None,
                tokens_in: 1,
                tokens_out: 1,
                cache_read: 0,
                cache_write: 0,
                cost: None,
                detail: None,
                command: None,
                context: None,
                before: None,
                call_end: None,
                diffs: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        let edit = seen.recv().await.unwrap().step;
        let read = seen.recv().await.unwrap().step;
        assert_eq!(edit.history_op, Some(made[0].op as u64));
        assert!(edit.revertible);
        assert_eq!(read.history_op, None, "a read step anchors no record");
    })
}

#[test]
fn an_edit_step_rescans_the_files_it_named() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let git = |args: &[&str]| {
            assert!(
                crate::proc::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .current_dir(&work)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q", "-b", "main"]);
        crate::fsio::write(work.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let hubs = Arc::new(crate::history::wire::Hubs::default());
        let state = dir.path().join("state");
        let (hub, tree) = hubs.of_tree(&state, &work).unwrap();
        // the hub's own write of a.txt, then the file on disk
        let cause = verdandi::Cause {
            session: Some("a1".into()),
            ..Default::default()
        };
        hub.on_agent_write(&tree, "a.txt", b"one\ntwo\n", "a1", cause, 10.5)
            .unwrap();
        crate::fsio::write(work.join("a.txt"), "one\ntwo\n").unwrap();
        // the agent's own edit tool wrote note.txt in its process: the hub never saw it
        crate::fsio::write(work.join("note.txt"), "new\n").unwrap();
        let writer = crate::coord::Writer {
            db: norn::store::CoordDb::spawn(dir.path().join("work.db")),
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: work.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: Some(Arc::new(crate::history::wire::Histories {
                hubs: hubs.clone(),
                state,
            })),
        };
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        let (claimed, rx_claimed) = tokio::sync::mpsc::unbounded_channel();
        crate::clock::spawn_untracked(module_path!(), claim_steps(rx, claimed, ctx.clone(), None));
        crate::clock::spawn_untracked(module_path!(), write_steps(rx_claimed, sink, ctx, None));
        // the step names note.txt as the mock does (relative) and a.txt as Claude does (absolute, in a diff)
        let abs = work.join("a.txt").to_string_lossy().into_owned();
        tx.send(ClosedStep {
            open: OpenStep {
                class: StepClass::Tool,
                start: 11.0,
                tool: Some("Edit note.txt".into()),
                tool_kind: Some("edit".into()),
                tool_id: None,
                message_id: None,
                key: 0,
                mcp: false,
                parent_tool: None,
            },
            end: 11.5,
            turn_id: None,
            tokens_in: 1,
            tokens_out: 1,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: Some(norn::write::work::StepDetail {
                path: Some("note.txt".into()),
                ..Default::default()
            }),
            command: None,
            context: None,
            before: None,
            call_end: None,
            diffs: vec![(abs, Some("one\n".into()), "one\ntwo\n".into())],
            cell: None,
        })
        .unwrap();
        seen.recv().await.unwrap();
        let (_, files) = hub.edits_against_base(&tree).unwrap().expect("the branch");
        let got: Vec<(&str, bool)> = files
            .iter()
            .map(|f| (f.path.as_str(), f.untracked))
            .collect();
        assert!(got.contains(&("note.txt", true)), "{got:?}");
        assert!(got.contains(&("a.txt", false)), "{got:?}");
        assert_eq!(
            hub.with(|h| h.count("op").unwrap()),
            2,
            "the hub's write once, the outside file once"
        );
    })
}
