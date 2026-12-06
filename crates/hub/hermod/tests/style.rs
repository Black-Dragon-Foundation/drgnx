//! A standing instruction text (the writing style) reaches every session a connection opens: the ACP `systemPrompt`
//! field when `initialize` advertises it, else the fallback the owner chose.
//! test-pattern: handshake (C): the agent is a `/bin/sh` script that answers each request in order and writes the line it
//! read to its stderr; a test reads those lines when the child has exited, so nothing waits on a clock.

use hermod::{
    ClientCaps, Conn, ConnOpts, ContentBlock, Event, ForkInto, StyleFallback, StyleRoute,
};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const STYLE: &str = "Write plain words.";

const INIT_PLAIN: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}}"#;
const INIT_STYLE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"systemPrompt":{"mode":{"override":{}}}}},"authMethods":[]}}"#;
const NEW: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#;
const EMPTY: &str = r#"{"jsonrpc":"2.0","id":3,"result":{}}"#;
const FORKED: &str = r#"{"jsonrpc":"2.0","id":5,"result":{"sessionId":"s2"}}"#;
const TURN: &str = r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#;
const TURN2: &str = r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#;

fn opts() -> ConnOpts {
    ConnOpts {
        deadline: Duration::from_secs(10),
        stderr_tail: 16000,
        ..ConnOpts::default()
    }
}

fn spec(script: &str) -> draugr::Spec {
    draugr::Spec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env: draugr::env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: false,
        pass_fds: vec![],
        new_session: false,
    }
}

/// A script that answers `initialize` with INIT, then each of ANSWERS to the next request, and writes every request it
/// read to its stderr.
fn script(init: &str, answers: &[&str]) -> String {
    let mut s = format!("read a; echo \"$a\" >&2; printf '%s\\n' '{init}'; ");
    for answer in answers {
        s.push_str(&format!(
            "read r; echo \"$r\" >&2; printf '%s\\n' '{answer}'; "
        ));
    }
    s.push_str("cat >/dev/null");
    s
}

/// The requests the script read after `initialize`, as the child ended (its stderr), parsed.
async fn requests(conn: Conn, mut rx: tokio::sync::mpsc::Receiver<Event>) -> Vec<Value> {
    drop(conn);
    loop {
        let ev = stund::real::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("an event in time")
            .expect("the channel is open");
        if let Event::Exit { stderr, .. } = ev {
            return stderr
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .skip(1)
                .collect();
        }
    }
}

async fn start(init: &str, answers: &[&str]) -> (Conn, tokio::sync::mpsc::Receiver<Event>) {
    let (conn, rx) = Conn::spawn(spec(&script(init, answers)), opts())
        .await
        .expect("spawn");
    conn.initialize(ClientCaps::default())
        .await
        .expect("initialize");
    (conn, rx)
}

fn expected() -> Value {
    json!({"mode": "append", "content": [{"type": "text", "text": STYLE}]})
}

fn say(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text(hermod::schema::v1::TextContent::new(
        text,
    ))]
}

// [C] handshake: an agent that advertises `sessionCapabilities.systemPrompt` gets the text as the ACP `systemPrompt`
// field (mode append, one text block) on `session/new`, `session/load`, `session/resume` and `session/fork`, and the
// text is in no `_meta`
#[test]
fn the_style_is_the_system_prompt_on_all_four_requests() {
    saman::block_on_current(async {
        let (conn, rx) = start(
            INIT_STYLE,
            &[
                NEW,
                EMPTY,
                r#"{"jsonrpc":"2.0","id":4,"result":{}}"#,
                FORKED,
            ],
        )
        .await;
        conn.set_style(STYLE, StyleFallback::Meta);
        assert_eq!(conn.style_route(), Some(StyleRoute::SystemPrompt));
        let sid = conn
            .new_session(
                Path::new("/work"),
                vec![],
                Some(json!({"claudeCode": {"x": 1}})),
            )
            .await
            .unwrap();
        conn.load_session(&sid, Path::new("/work"), vec![], None)
            .await
            .unwrap();
        conn.resume_session(&sid, Path::new("/work"), vec![], None)
            .await
            .unwrap();
        let forked = conn
            .fork_into(ForkInto {
                source: sid,
                cwd: "/work".into(),
                mcp: vec![],
                at: None,
                meta: None,
            })
            .await
            .unwrap();
        assert_eq!(&*forked.0, "s2");
        let sent = requests(conn, rx).await;
        let methods: Vec<&str> = sent.iter().map(|r| r["method"].as_str().unwrap()).collect();
        assert_eq!(
            methods,
            [
                "session/new",
                "session/load",
                "session/resume",
                "session/fork"
            ]
        );
        for r in &sent {
            assert_eq!(r["params"]["systemPrompt"], expected(), "{r}");
            assert!(r["params"]["_meta"]["systemPrompt"].is_null(), "{r}");
        }
        assert_eq!(sent[0]["params"]["_meta"]["claudeCode"]["x"], 1);
    })
}

// [C] handshake: with no text set, no request carries a `systemPrompt` (the hub adds no text when there is no style)
#[test]
fn with_no_style_nothing_is_added() {
    saman::block_on_current(async {
        let (conn, rx) = start(INIT_STYLE, &[NEW]).await;
        assert_eq!(conn.style_route(), None);
        conn.new_session(Path::new("/work"), vec![], None)
            .await
            .unwrap();
        let sent = requests(conn, rx).await;
        assert!(sent[0]["params"]["systemPrompt"].is_null(), "{}", sent[0]);
        assert!(sent[0]["params"]["_meta"].is_null(), "{}", sent[0]);
    })
}

// [C] handshake: an agent with no `systemPrompt` and the Meta fallback gets `_meta.systemPrompt.append`, merged into the
// meta the caller gave, and no `systemPrompt` field
#[test]
fn the_meta_fallback_is_the_adapters_own_extension() {
    saman::block_on_current(async {
        let (conn, rx) = start(INIT_PLAIN, &[NEW]).await;
        conn.set_style(STYLE, StyleFallback::Meta);
        assert_eq!(conn.style_route(), Some(StyleRoute::Meta));
        conn.new_session(
            Path::new("/work"),
            vec![],
            Some(json!({"claudeCode": {"options": {"a": 1}}})),
        )
        .await
        .unwrap();
        let sent = requests(conn, rx).await;
        let p = &sent[0]["params"];
        assert!(p["systemPrompt"].is_null(), "{p}");
        assert_eq!(p["_meta"]["systemPrompt"]["append"], STYLE);
        assert_eq!(p["_meta"]["claudeCode"]["options"]["a"], 1);
    })
}

// [C] handshake: with the first-prompt fallback the opening request has no text, and the first prompt of the session
// has the text as a block of its own before the user's; the second prompt has only the user's
#[test]
fn the_first_prompt_fallback_carries_the_text_once() {
    saman::block_on_current(async {
        let (conn, rx) = start(INIT_PLAIN, &[NEW, TURN, TURN2]).await;
        conn.set_style(STYLE, StyleFallback::FirstPrompt);
        assert_eq!(conn.style_route(), Some(StyleRoute::FirstPrompt));
        let sid = conn
            .new_session(Path::new("/work"), vec![], None)
            .await
            .unwrap();
        conn.prompt(&sid, say("hello"), None).await.unwrap();
        conn.prompt(&sid, say("again"), None).await.unwrap();
        let sent = requests(conn, rx).await;
        assert!(sent[0]["params"]["systemPrompt"].is_null());
        assert!(sent[0]["params"]["_meta"].is_null());
        let first = sent[1]["params"]["prompt"].as_array().unwrap();
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(first[0]["text"].as_str().unwrap().contains(STYLE));
        assert_eq!(first[1]["text"], "hello");
        let second = sent[2]["params"]["prompt"].as_array().unwrap();
        assert_eq!(second.len(), 1, "{second:?}");
        assert_eq!(second[0]["text"], "again");
    })
}
