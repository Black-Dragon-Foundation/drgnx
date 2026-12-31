//! The structural tools through the real hub: `search/symbols` and `search/outline`, the MCP `symbols` and `outline`
//! tools on a session's `search.sock`.
//!
//! test-pattern: pure (D) for the registry; handshake (C) for the rest: the hub answers a ping when it is ready, a
//! session's socket is there when `mcp/session` has answered, and a worktree's view is read until it is seeded
//! (`skuld::wait_until`, whose deadline only bounds a failure).

use crate::support;

use erindi::{Hub as Link, Opts};
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation, ProtocolVersion,
};
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use runstav::methods::search::StatusAnswer;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use support::{Client, FAILED_AFTER, Hub, Root};

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

const FILES: &[(&str, &str)] = &[
    (
        "core/hub.el",
        ";;; hub.el\n\n(defun drgnx-hub-call (method)\n  \"Send METHOD to the hub.\"\n  (ignore method))\n",
    ),
    (
        "src/widget.rs",
        "/// Makes a widget.\npub fn make_widget() -> Widget {\n    Widget\n}\n\npub struct Widget;\n\nimpl Widget {\n    pub fn size(&self) -> u32 {\n        1\n    }\n}\n",
    ),
    (
        "tests/widget_test.rs",
        "fn make_widget_test() {\n    make_widget();\n}\n",
    ),
    ("src/user.rs", "fn use_widget() {\n    make_widget();\n}\n"),
    (
        "src/server.key",
        "fn hidden_fn() {\n    make_widget();\n}\n",
    ),
];

/// A project at `<home>/NAME` of FILES, and a linked worktree of it, `NAME-wt` on branch `topic`, with a new file.
fn project(b: &saman::Blocking, root: &Root, name: &str) -> (PathBuf, PathBuf) {
    let dir = root.dir.path().join("h").join(name);
    eitri::fs::create_dir_all(b, &dir).unwrap();
    git(b, &dir, &["init", "-q"]);
    for (p, text) in FILES {
        let f = dir.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::fs::write(b, f, text).unwrap();
    }
    git(b, &dir, &["add", "-A"]);
    git(b, &dir, &["commit", "-q", "-m", "one"]);
    let wt = root.dir.path().join("h").join(format!("{name}-wt"));
    git(
        b,
        &dir,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    eitri::fs::write(
        b,
        wt.join("src/branch.rs"),
        "pub fn branch_only() {\n    make_widget();\n}\n",
    )
    .unwrap();
    (dir, wt)
}

fn settings(b: &saman::Blocking, root: &Root, body: &str) {
    let dir = root.dir.path().join("h/c");
    eitri::fs::create_dir_all(b, &dir).unwrap();
    eitri::fs::write(b, dir.join("settings.toml"), format!("{body}\n")).unwrap();
}

fn ready(b: &saman::Blocking, root: &Root) -> (Hub, Client) {
    let mut hub = Hub::start(b, root, 1);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    (hub, c)
}

fn call(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    c.answer(id).0
}

/// Until the base pass of the project at PROJ has landed in the index. The first answer after a hub starts waits for the
/// pass at most the gate's wait (150 ms) and then answers from the stored rows, naming `base-pass` as its lag: that is the
/// design, and how long the pass takes is the machine's. The index publishes each snapshot it makes as a change of the
/// bus store `hrafn/<id>`; this follows that store, and each change is one look at the gate's own word (`fresh.view.lags`).
/// It returns at the first answer that names no `base-pass`; the test then asks once and asserts the whole answer.
/// The pass writes its rows in batches and the index publishes one snapshot for each, so the last batch is not known from
/// outside; after its end, an answer that named the lag is told by one more change. The gate's own word in the answer is
/// what says the pass has ended, and a change of the store is what says it is worth asking again.
async fn base_pass_done(b: &saman::Blocking, root: &Root, proj: &Path) {
    let link = Link::open_at(
        root.socket(b),
        Opts::default(),
        &saman::Handle::current().unwrap(),
    );
    skuld::wait_until_async("the link is ready", FAILED_AFTER.as_secs(), || async {
        link.state().is_ready().then_some(())
    })
    .await;
    let call_in = std::time::Duration::from_secs(30);
    // the first read opens the index and names it
    let first: StatusAnswer = link
        .call("search/status", &json!({ "root": proj }), call_in)
        .await
        .unwrap();
    let store = format!("hrafn/{}", first.id);
    let changes = std::cell::RefCell::new(link.follow(&[store.as_str()]));
    loop {
        let a: Value = link
            .call(
                "search/symbols",
                &json!({"root": proj, "name": "make_widget"}),
                call_in,
            )
            .await
            .unwrap();
        let lagging = a["fresh"]["view"]["lags"]
            .as_array()
            .is_some_and(|l| l.iter().any(|l| l["why"] == "base-pass"));
        if !lagging {
            return;
        }
        skuld::wait_until_async(
            "the index's next change",
            FAILED_AFTER.as_secs(),
            || async { changes.borrow_mut().try_recv().ok() },
        )
        .await;
    }
}

/// The answer to METHOD that names no `base-pass`: the proof of the watcher came in the question's short time. On a busy
/// machine it can come later, the answer then says so, and the question is asked again.
fn complete(c: &mut Client, method: &str, params: &Value) -> Value {
    let mut id = 700;
    skuld::wait_until(
        "an answer without a base-pass lag",
        FAILED_AFTER.as_secs(),
        || {
            id += 1;
            let a = call(c, id, method, params.clone());
            let lags = &a["result"]["fresh"]["view"]["lags"];
            let waits = lags
                .as_array()
                .is_some_and(|l| l.iter().any(|l| l["why"] == "base-pass"));
            (!waits).then_some(a)
        },
    )
}

macro_rules! mcp_on {
    ($r:expr, $w:expr) => {{
        ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("tools-test", "0"),
        )
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
        .serve_with_lifecycle(($r, $w), ClientLifecycleMode::Initialize)
        .await
        .unwrap()
    }};
}

fn args(v: Value) -> serde_json::Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn text_of(r: &rmcp::model::CallToolResult) -> String {
    r.content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default()
}

/// Pattern D. The new methods are the user's alone: an agent's way in is its MCP tools.
#[test]
fn the_methods_are_the_users() {
    use runstav::registry::{Class, find};
    for m in [
        "search/symbols",
        "search/outline",
        "search/why",
        "search/map",
        "search/usages",
    ] {
        let method = find(m).unwrap_or_else(|| panic!("{m} is not in the registry"));
        assert_eq!(method.classes, &[Class::User], "{m}");
        assert!(!method.writes, "{m}");
    }
}

fn why(c: &mut Client, id: u64, root: &Path, path: &str) -> Value {
    let a = call(c, id, "search/why", json!({"root": root, "path": path}));
    assert!(a.get("error").is_none(), "{a}");
    a["result"].clone()
}

/// The user's rules for the project NAME, as the editor sends them (`config/settings`).
fn user_rules(c: &mut Client, id: u64, name: &str, rules: Value) {
    let a = call(
        c,
        id,
        "config/settings",
        json!({"project": name,
               "overrides": [{"name": "search.rules", "source": "test", "value": rules}]}),
    );
    assert!(a.get("error").is_none(), "{a}");
}

/// Pattern C. Which layer and which rule decided a file, for each of the three layers, the fixed refusals and a file no
/// rule touches.
#[test]
fn why_names_layer_and_rule() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        eitri::fs::create_dir_all(b, proj.join(".drgnx")).unwrap();
        eitri::fs::write(
            b,
            proj.join(".drgnx/search.toml"),
            "ignore = [\"src/user.rs\"]\n",
        )
        .unwrap();
        let (hub, mut c) = ready(b, &root);
        user_rules(
            &mut c,
            1,
            "proj",
            json!({"ignore": ["core/hub.el"], "no-embed": ["src/widget.rs"]}),
        );
        let r = why(&mut c, 2, &proj, "docs/logo.svg");
        assert_eq!(
            (r["verdict"].clone(), r["layer"].clone(), r["list"].clone()),
            (json!("ignored"), json!("builtin"), json!("ignore")),
            "{r}"
        );
        assert_eq!(r["rule"], "*.svg");
        let r = why(&mut c, 3, &proj, "src/user.rs");
        assert_eq!(
            (r["verdict"].clone(), r["layer"].clone(), r["list"].clone()),
            (json!("ignored"), json!("repo"), json!("ignore")),
            "{r}"
        );
        assert_eq!(r["rule"], "src/user.rs");
        let r = why(&mut c, 4, &proj, "core/hub.el");
        assert_eq!(
            (r["verdict"].clone(), r["layer"].clone(), r["list"].clone()),
            (json!("ignored"), json!("user"), json!("ignore")),
            "{r}"
        );
        assert_eq!(r["rule"], "core/hub.el");
        let r = why(&mut c, 5, &proj, "src/widget.rs");
        assert_eq!(
            (r["verdict"].clone(), r["layer"].clone(), r["list"].clone()),
            (json!("no-embed"), json!("user"), json!("no-embed")),
            "{r}"
        );
        let r = why(&mut c, 6, &proj, "src/server.key");
        assert_eq!(r["verdict"], "ignored", "{r}");
        assert_eq!(r["layer"], "builtin", "{r}");
        let r = why(&mut c, 7, &proj, "tests/widget_test.rs");
        assert_eq!(
            (r["verdict"].clone(), r["list"].clone()),
            (json!("index"), json!("default")),
            "{r}"
        );
        assert!(r.get("rule").is_none(), "{r}");
        // a bad path is the caller's error
        let a = call(
            &mut c,
            8,
            "search/why",
            json!({"root": proj, "path": "../x"}),
        );
        assert_eq!(a["error"]["path"], "path", "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The user's layer belongs to the project it was sent for.
#[test]
fn user_rules_are_per_project() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (other, _owt) = project(b, &root, "other");
        let (hub, mut c) = ready(b, &root);
        user_rules(&mut c, 1, "proj", json!({"ignore": ["core/hub.el"]}));
        let mine = why(&mut c, 2, &proj, "core/hub.el");
        assert_eq!(
            (mine["verdict"].clone(), mine["layer"].clone()),
            (json!("ignored"), json!("user")),
            "{mine}"
        );
        let theirs = why(&mut c, 3, &other, "core/hub.el");
        assert_eq!(theirs["verdict"], "index", "{theirs}");
        // and a rule the editor takes back is gone at the next question
        user_rules(&mut c, 4, "proj", json!({}));
        assert_eq!(why(&mut c, 5, &proj, "core/hub.el")["verdict"], "index");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. Definitions by name and a file's outline, from the index: lines, signature, doc line, nesting; code
/// before tests; a secret-looking file is never there; the freshness of the answer comes with it.
#[test]
fn symbols_and_outline_answer_from_the_index() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let a = call(
            &mut c,
            1,
            "search/symbols",
            json!({"root": proj, "name": "drgnx-hub-call"}),
        );
        let r = &a["result"];
        assert_eq!(r["matched"], "exact", "{a}");
        let s = &r["symbols"][0];
        assert_eq!(s["path"], "core/hub.el", "{a}");
        assert_eq!(
            (s["line_start"].clone(), s["line_end"].clone()),
            (json!(3), json!(5))
        );
        assert_eq!(s["sig"], "(defun drgnx-hub-call (method)");
        assert_eq!(s["doc1"], "Send METHOD to the hub.");
        assert_eq!(r["fresh"]["files_pending"], 0, "{a}");
        assert_eq!(r["fresh"]["view"]["state"], "base", "{a}");

        let a = call(
            &mut c,
            2,
            "search/symbols",
            json!({"root": proj, "name": "make_wid"}),
        );
        let paths: Vec<&str> = a["result"]["symbols"]
            .as_array()
            .unwrap_or_else(|| panic!("{a}"))
            .iter()
            .map(|s| s["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["src/widget.rs", "tests/widget_test.rs"], "{a}");
        assert_eq!(a["result"]["matched"], "prefix");

        let a = call(
            &mut c,
            3,
            "search/symbols",
            json!({"root": proj, "name": "hidden_fn"}),
        );
        assert_eq!(a["result"]["symbols"], json!([]), "{a}");

        let a = call(
            &mut c,
            4,
            "search/outline",
            json!({"root": proj, "path": "src/widget.rs"}),
        );
        let names: Vec<(String, u64)> = a["result"]["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("{a}"))
            .iter()
            .map(|e| {
                (
                    e["name"].as_str().unwrap().to_string(),
                    e["depth"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("make_widget".to_string(), 0),
                ("Widget".to_string(), 0),
                ("Widget".to_string(), 0),
                ("size".to_string(), 1)
            ]
        );
        assert_eq!(a["result"]["lang"], "rust");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The plan's `commit-then-symbols` case, through a real hub (the conformance harness cannot take the token out of
/// the text of a `tx/check` answer, as a capture is a whole value). A new file goes into a session's overlay (`change/edit`),
/// is checked (`tx/check` gives the token) and committed (`tx/commit`); the next `search/symbols` answer finds its definition
/// at once and says `exact`, through the closure of the files whose parse is owed. Before the commit, the disk has no such file.
#[test]
fn after_a_commit_the_next_symbols_answer_is_exact_through_the_owed_closure() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let session = "ext:claude:1-ab";
        let a = call(
            &mut c,
            1,
            "change/edit",
            json!({"root": proj, "session": session, "changes": [
                {"path": "src/fresh.rs", "create": true, "new": "pub fn brand_new_fn() -> u32 {\n    7\n}\n"}
            ]}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        let fresh = proj.join("src/fresh.rs");
        assert!(
            eitri::fs::read_to_string(b, &fresh).is_err(),
            "the disk is not written"
        );
        let a = call(
            &mut c,
            2,
            "tx/check",
            json!({"root": proj, "session": session}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        let text = a["result"]["text"].as_str().unwrap_or_default();
        let token = text
            .lines()
            .find_map(|l| l.strip_prefix("token: "))
            .unwrap_or_else(|| panic!("no token in {text}"))
            .trim()
            .to_owned();
        let a = call(
            &mut c,
            3,
            "tx/commit",
            json!({"root": proj, "session": session, "token": token}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        assert_eq!(
            eitri::fs::read_to_string(b, &fresh).unwrap(),
            "pub fn brand_new_fn() -> u32 {\n    7\n}\n",
            "the commit wrote the file"
        );
        let a = call(
            &mut c,
            4,
            "search/symbols",
            json!({"root": proj, "name": "brand_new_fn"}),
        );
        let r = &a["result"];
        assert_eq!(r["matched"], "exact", "{a}");
        assert_eq!(r["symbols"][0]["path"], "src/fresh.rs", "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A file saved just now answers from the bytes on disk through the hub's tools, whether its parse is owed or
/// done: the first call after the save has the new definition in `symbols` and in `outline`, with no `owed` lag (the
/// hub's read-time closure, `Project::live_of`, and the lag text of `Hub::fresh`).
#[test]
fn a_saved_file_answers_from_the_disk_through_the_tools() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        // the index's first pass has ended (a definition that is in the files answers): a file saved before it ends is
        // read by that pass or owed to the next, which is the index's state and not what this row is about
        let mut id = 500;
        skuld::wait_until(
            "the project's base is built",
            FAILED_AFTER.as_secs(),
            || {
                id += 1;
                let a = call(
                    &mut c,
                    id,
                    "search/symbols",
                    json!({"root": proj, "name": "make_widget"}),
                );
                (a["result"]["fresh"]["view"]["lags"].is_null()
                    && a["result"]["symbols"]
                        .as_array()
                        .is_some_and(|s| !s.is_empty()))
                .then_some(())
            },
        );
        let a = call(
            &mut c,
            1,
            "search/symbols",
            json!({"root": proj, "name": "late_widget"}),
        );
        assert_eq!(a["result"]["symbols"], json!([]), "not there yet: {a}");
        let new = format!(
            "pub fn late_widget() -> u32 {{\n    7\n}}\n\n{}",
            FILES[1].1
        );
        eitri::fs::write(b, proj.join("src/widget.rs"), new).unwrap();
        let lags = |a: &Value| -> Vec<String> {
            a["result"]["fresh"]["view"]["lags"]
                .as_array()
                .map(|l| {
                    l.iter()
                        .map(|l| l["why"].as_str().unwrap().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        let a = call(
            &mut c,
            2,
            "search/symbols",
            json!({"root": proj, "name": "late_widget"}),
        );
        let s = &a["result"]["symbols"][0];
        assert_eq!(s["path"], "src/widget.rs", "{a}");
        assert_eq!(s["line_start"], 1, "{a}");
        assert!(!lags(&a).contains(&"owed".to_string()), "{a}");
        let o = call(
            &mut c,
            3,
            "search/outline",
            json!({"root": proj, "path": "src/widget.rs"}),
        );
        assert_eq!(o["result"]["entries"][0]["name"], "late_widget", "{o}");
        assert_eq!(o["result"]["entries"][1]["name"], "make_widget", "{o}");
        assert!(!lags(&o).contains(&"owed".to_string()), "{o}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The map ranks the used definition first and keeps to its budget; the usages of a name come under the
/// definition that uses them, code before tests, never from a secret-looking file.
#[test]
fn map_and_usages_answer_from_the_index() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let a = call(
            &mut c,
            1,
            "search/map",
            json!({"root": proj, "budget": 512}),
        );
        let r = &a["result"];
        assert_eq!(r["files"][0]["path"], "src/widget.rs", "{a}");
        assert_eq!(r["files"][0]["defs"][0]["name"], "make_widget", "{a}");
        assert!(r["tokens"].as_u64().unwrap() <= 512, "{a}");
        assert_eq!(
            r["files_total"], 3,
            "the code files (the secret-looking one is never indexed): {a}"
        );
        let text = r["text"].as_str().unwrap();
        assert!(
            text.starts_with("src/widget.rs:\n   2│ pub fn make_widget() -> Widget\n"),
            "{text}"
        );
        assert!(text.ends_with(", budget 512"), "{text}");
        assert_eq!(r["fresh"]["view"]["state"], "base", "{a}");

        let a = call(
            &mut c,
            2,
            "search/usages",
            json!({"root": proj, "name": "make_widget"}),
        );
        let r = &a["result"];
        assert_eq!(r["defined"][0]["path"], "src/widget.rs", "{a}");
        let got: Vec<(String, u64, String)> = r["usages"]
            .as_array()
            .unwrap_or_else(|| panic!("{a}"))
            .iter()
            .map(|u| {
                (
                    u["path"].as_str().unwrap().to_string(),
                    u["line"].as_u64().unwrap(),
                    u["enclosing"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("src/user.rs".to_string(), 2, "use_widget".to_string()),
                (
                    "tests/widget_test.rs".to_string(),
                    2,
                    "make_widget_test".to_string()
                ),
            ],
            "{a}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern D on the hub's checks. Arguments outside the root or the limits are refused with the field they name.
#[test]
fn bad_arguments_are_refused() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        for (id, method, params, field) in [
            (
                1,
                "search/outline",
                json!({"root": proj, "path": "../x.rs"}),
                "path",
            ),
            (
                2,
                "search/outline",
                json!({"root": proj, "path": "/etc/passwd"}),
                "path",
            ),
            (
                3,
                "search/outline",
                json!({"root": proj, "path": "src/none.rs"}),
                "path",
            ),
            (
                4,
                "search/outline",
                json!({"root": proj, "path": "src/server.key"}),
                "path",
            ),
            (
                5,
                "search/symbols",
                json!({"root": proj, "name": ""}),
                "name",
            ),
            (
                6,
                "search/symbols",
                json!({"root": proj, "name": "(", "match": "regex"}),
                "name",
            ),
            (
                7,
                "search/symbols",
                json!({"root": proj, "name": "x", "k": 0}),
                "k",
            ),
            (
                8,
                "search/symbols",
                json!({"root": proj, "name": "x", "path": "../*"}),
                "path",
            ),
            (
                9,
                "search/map",
                json!({"root": proj, "budget": 255}),
                "budget",
            ),
            (
                10,
                "search/map",
                json!({"root": proj, "budget": 32001}),
                "budget",
            ),
            (
                11,
                "search/map",
                json!({"root": proj, "focus": ["../x.rs"]}),
                "focus",
            ),
            (
                12,
                "search/map",
                json!({"root": proj, "focus": ["/etc/passwd"]}),
                "focus",
            ),
            (
                13,
                "search/map",
                json!({"root": proj, "focus": vec!["src/user.rs"; 51]}),
                "focus",
            ),
            (
                14,
                "search/map",
                json!({"root": proj, "names": vec!["x"; 51]}),
                "names",
            ),
            (
                15,
                "search/usages",
                json!({"root": proj, "name": ""}),
                "name",
            ),
            (
                16,
                "search/usages",
                json!({"root": proj, "name": "x", "cursor": "7b7d"}),
                "cursor",
            ),
        ] {
            let a = call(&mut c, id, method, params);
            assert_eq!(a["error"]["path"], field, "{id}: {a}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. From a linked worktree the tools answer from its view; `base: true` from the base.
/// A file of one long line with many places, as a minified page is: no answer that shows lines carries the line.
#[test]
fn a_file_of_one_long_line_answers_with_cut_rows() {
    saman::entry(|b2| {
        let root = Root::new(b2);
        let (proj, _wt) = project(b2, &root, "proj");
        // under the size that is searched and parsed, with some 20,000 places on one line
        let line = format!("fn page() {{ {}}}\n", "make_widget(); ".repeat(50_000));
        assert!(line.len() > 600_000);
        eitri::fs::write(b2, proj.join("src/page.rs"), line).unwrap();
        git(b2, &proj, &["add", "-A"]);
        git(b2, &proj, &["commit", "-q", "-m", "a long line"]);
        let (hub, mut c) = ready(b2, &root);
        let mut id = 10;
        let uses = skuld::wait_until("the page is indexed", FAILED_AFTER.as_secs(), || {
            id += 1;
            let params = json!({"root": proj, "name": "make_widget"});
            let a = call(&mut c, id, "search/usages", params);
            let found = a["result"]["usages"].as_array()?;
            found
                .iter()
                .any(|u| u["path"] == "src/page.rs")
                .then_some(a)
        });
        let size = uses.to_string().len();
        assert!(size < 64 << 10, "search/usages: {size} bytes");
        let found = call(
            &mut c,
            2,
            "search/query",
            json!({"root": proj, "text": "make_widget", "mode": "text"}),
        );
        let exact = found["result"]["exact"].as_array().expect("hits");
        // one answer holds at most so many hits, and each of them is of that line
        assert!(exact.len() > 100, "{}", exact.len());
        assert!(
            exact
                .iter()
                .all(|h| h["text"].as_str().is_some_and(|t| t.len() <= 400))
        );
        let size = found.to_string().len();
        assert!(size < 16 << 20, "search/query: {size} bytes");
        hub.end(b2);
    })
    .unwrap();
}

#[test]
fn a_worktree_root_answers_from_its_view() {
    saman::entry(|b2| {
        let root = Root::new(b2);
        let (_proj, wt) = project(b2, &root, "proj");
        let (hub, mut c) = ready(b2, &root);
        let mut id = 10;
        let a = skuld::wait_until(
            "the worktree's view is seeded",
            FAILED_AFTER.as_secs(),
            || {
                id += 1;
                let a = call(
                    &mut c,
                    id,
                    "search/symbols",
                    json!({"root": wt, "name": "branch_only"}),
                );
                let state = a["result"]["fresh"]["view"]["state"].clone();
                (state == "live" || state == "unwatched").then_some(a)
            },
        );
        assert_eq!(a["result"]["symbols"][0]["path"], "src/branch.rs", "{a}");
        assert!(a["result"]["fresh"]["view"]["worktree"].is_string(), "{a}");
        let b = call(
            &mut c,
            2,
            "search/symbols",
            json!({"root": wt, "name": "branch_only", "base": true}),
        );
        assert_eq!(b["result"]["symbols"], json!([]), "{b}");
        let o = call(
            &mut c,
            3,
            "search/outline",
            json!({"root": wt, "path": "src/branch.rs"}),
        );
        assert_eq!(o["result"]["entries"][0]["name"], "branch_only", "{o}");
        // the worktree's new file uses make_widget; the base does not see it
        let usages = |a: &Value| -> Vec<String> {
            a["result"]["usages"]
                .as_array()
                .unwrap_or_else(|| panic!("{a}"))
                .iter()
                .map(|u| u["path"].as_str().unwrap().to_string())
                .collect()
        };
        let u = call(
            &mut c,
            4,
            "search/usages",
            json!({"root": wt, "name": "make_widget"}),
        );
        assert!(usages(&u).contains(&"src/branch.rs".to_string()), "{u}");
        let u = call(
            &mut c,
            5,
            "search/usages",
            json!({"root": wt, "name": "make_widget", "base": true}),
        );
        assert!(!usages(&u).contains(&"src/branch.rs".to_string()), "{u}");
        let m = call(&mut c, 6, "search/map", json!({"root": wt}));
        assert!(m["result"]["fresh"]["view"]["worktree"].is_string(), "{m}");
        hub.end(b2);
    })
    .unwrap();
}

/// Pattern C. Several names in one call (`names`): each answered under its own name, in the order given, a missing one
/// with none; the same for usages; the MCP tools say "not found" for it.
#[test]
fn symbols_takes_a_list_of_names() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
        let root = Root::new(b);
        settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        base_pass_done(b, &root, &proj).await;
        let a = call(
            &mut c,
            1,
            "search/symbols",
            json!({"root": proj, "names": ["make_widget", "drgnx-hub-call", "no_such_name"]}),
        );
        let groups = a["result"]["by_name"]
            .as_array()
            .unwrap_or_else(|| panic!("{a}"));
        let got: Vec<(String, Vec<String>)> = groups
            .iter()
            .map(|g| {
                (
                    g["name"].as_str().unwrap().to_string(),
                    g["symbols"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s["path"].as_str().unwrap().to_string())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("make_widget".to_string(), vec!["src/widget.rs".to_string()]),
                ("drgnx-hub-call".to_string(), vec!["core/hub.el".to_string()]),
                ("no_such_name".to_string(), vec![]),
            ],
            "{a}"
        );
        let a = call(
            &mut c,
            2,
            "search/usages",
            json!({"root": proj, "names": ["make_widget", "use_widget"]}),
        );
        let groups = a["result"]["by_name"]
            .as_array()
            .unwrap_or_else(|| panic!("{a}"));
        assert_eq!(groups.len(), 2, "{a}");
        assert_eq!(groups[0]["name"], "make_widget", "{a}");
        assert_eq!(groups[0]["usages"][0]["path"], "src/user.rs", "{a}");
        assert_eq!(groups[1]["defined"][0]["path"], "src/user.rs", "{a}");
        // the MCP tools: grouped text, "not found" for a missing name
        let s = call(
            &mut c,
            3,
            "mcp/session",
            json!({"agent": "s-names", "cwd": proj, "owner": std::process::id()}),
        );
        let sock = PathBuf::from(
            s["result"]["socket"]
                .as_str()
                .unwrap_or_else(|| panic!("{s}")),
        );
        let stream = tokio::net::UnixStream::connect(sock.with_file_name("search.sock"))
            .await
            .unwrap();
        let (r, w) = stream.into_split();
        let client = mcp_on!(r, w);
        let r = client
            .call_tool(
                CallToolRequestParams::new("symbols")
                    .with_arguments(args(json!({"names": ["make_widget", "no_such_name"]}))),
            )
            .await
            .unwrap();
        let text = text_of(&r);
        assert!(
            text.starts_with(
                "make_widget:\nsrc/widget.rs:2-4 pub fn make_widget() -> Widget\nno_such_name: not found\n"
            ),
            "{text}"
        );
        let r = client
            .call_tool(
                CallToolRequestParams::new("find_usages")
                    .with_arguments(args(json!({"names": ["make_widget", "no_such_name"]}))),
            )
            .await
            .unwrap();
        let text = text_of(&r);
        assert!(
            text.starts_with("make_widget: defined at src/widget.rs:2-4; usages by name only\n"),
            "{text}"
        );
        assert!(
            text.contains("\nno_such_name: no definition in the index; usages by name only\nno usages\n"),
            "{text}"
        );
        client.cancel().await.unwrap();
        hub.end(b);
    })).unwrap()
}

/// Pattern D on the checks. `names` and `name` together are refused, as are an empty list and more than 20 names, by the
/// hub and by the MCP tools.
#[test]
fn a_names_list_and_a_name_are_refused_together() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        let many: Vec<String> = (0..21).map(|i| format!("n{i}")).collect();
        for (id, method, params, field) in [
            (
                1,
                "search/symbols",
                json!({"root": proj, "name": "a", "names": ["b"]}),
                "names",
            ),
            (
                2,
                "search/symbols",
                json!({"root": proj, "names": []}),
                "names",
            ),
            (
                3,
                "search/symbols",
                json!({"root": proj, "names": many}),
                "names",
            ),
            (4, "search/symbols", json!({"root": proj}), "name"),
            (
                5,
                "search/usages",
                json!({"root": proj, "name": "a", "names": ["b"]}),
                "names",
            ),
            (
                6,
                "search/usages",
                json!({"root": proj, "names": [""]}),
                "names",
            ),
        ] {
            let a = call(&mut c, id, method, params);
            assert_eq!(a["error"]["path"], field, "{id}: {a}");
        }
        for tool in kvedja::mcp::tools().iter() {
            if !matches!(tool.name(), "symbols" | "find_usages") {
                continue;
            }
            let e = tool
                .check(&json!({"name": "a", "names": ["b"]}))
                .unwrap_err();
            assert_eq!(e.path, "names", "{}", tool.name());
            assert!(tool.check(&json!({"names": ["a", "b"]})).is_ok());
        }
        hub.end(b);
    })
    .unwrap();
}

/// The tools a search socket lists, by name.
/// A session's search tools; `index_list` and `index_status` read the index's state (§11A: agents see it, the user
/// changes it); `commits` and `commit` ask the history (§11B).
const TOOLS: [&str; 14] = [
    "commit",
    "commits",
    "files",
    "find_usages",
    "index_list",
    "index_status",
    "outline",
    "repo_map",
    "scope_bases",
    "search",
    "searches",
    "symbol_at",
    "symbols",
    "why",
];

/// Pattern C. A session's search socket serves the three tools; their text answers; refusals are tool errors.
#[test]
fn the_session_socket_serves_symbols_and_outline() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let (proj, _wt) = project(b, &root, "proj");
            let (hub, mut c) = ready(b, &root);
            base_pass_done(b, &root, &proj).await;
            let a = call(
                &mut c,
                1,
                "mcp/session",
                json!({"agent": "s-tools", "cwd": proj, "owner": std::process::id()}),
            );
            let sock = PathBuf::from(
                a["result"]["socket"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{a}")),
            );
            let stream = tokio::net::UnixStream::connect(sock.with_file_name("search.sock"))
                .await
                .unwrap();
            let (r, w) = stream.into_split();
            let client = mcp_on!(r, w);
            let tools = client.list_all_tools().await.unwrap();
            assert_eq!(
                tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
                TOOLS
            );
            // the index's state, read only (§11A): this project's status, and every root in the list
            let r = client
                .call_tool(
                    CallToolRequestParams::new("index_status").with_arguments(args(json!({}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.contains(" files, ") && text.contains("tier 2"),
                "{text}"
            );
            let r = client
                .call_tool(CallToolRequestParams::new("index_list").with_arguments(args(json!({}))))
                .await
                .unwrap();
            let text = text_of(&r);
            let real = eitri::fs::canonicalize_async(&proj).await.unwrap();
            assert!(text.contains(&*real.to_string_lossy()), "{text}");
            for verb in ["index_pause", "index_stop", "index_delete"] {
                let r = client
                    .call_tool(CallToolRequestParams::new(verb).with_arguments(args(json!({}))))
                    .await;
                assert!(r.is_err(), "{verb}: {r:?}");
            }
            let r = client
                .call_tool(
                    CallToolRequestParams::new("symbols")
                        .with_arguments(args(json!({"name": "make_widget"}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.starts_with("src/widget.rs:2-4 pub fn make_widget() -> Widget\n"),
                "{text}"
            );
            assert!(
                !text.contains("; exact"),
                "a normal answer has no view line: {text}"
            );
            let r = client
                .call_tool(
                    CallToolRequestParams::new("outline")
                        .with_arguments(args(json!({"path": "src/widget.rs", "docs": false}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.starts_with("src/widget.rs (rust)\n2-4 pub fn make_widget() -> Widget\n"),
                "{text}"
            );
            assert!(
                text.contains("\n 9-11 pub fn size(&self) -> u32\n"),
                "{text}"
            );
            let r = client
                .call_tool(
                    CallToolRequestParams::new("repo_map")
                        .with_arguments(args(json!({"budget": 512}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.starts_with("src/widget.rs:\n   2│ pub fn make_widget() -> Widget\n"),
                "{text}"
            );
            assert!(text.contains("\nmap: "), "{text}");
            let r = client
                .call_tool(
                    CallToolRequestParams::new("find_usages")
                        .with_arguments(args(json!({"name": "make_widget"}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.starts_with(
                    "make_widget: defined at src/widget.rs:2-4; usages by name only\n"
                ),
                "{text}"
            );
            assert!(
                text.contains("\nsrc/user.rs\n2:make_widget();  in use_widget\n"),
                "{text}"
            );
            assert!(!text.contains("server.key"), "{text}");
            for (tool, bad) in [
                ("outline", json!({"path": "/etc/passwd"})),
                ("outline", json!({"path": "src/server.key"})),
                ("outline", json!({"path": "x", "extra": 1})),
                ("repo_map", json!({"focus": ["/etc/passwd"]})),
                ("repo_map", json!({"budget": 10})),
                ("find_usages", json!({"name": ""})),
            ] {
                let r = client
                    .call_tool(CallToolRequestParams::new(tool).with_arguments(args(bad.clone())))
                    .await;
                let refused = match r {
                    Ok(r) => r.is_error == Some(true),
                    Err(_) => true,
                };
                assert!(refused, "{tool} {bad}");
            }
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C (Task 36 Wave B). The tools a session's socket got in Wave B answer through the real hub: `why`,
/// `symbol_at`, `scope_bases`, `searches`, `find_usages` with a glob, and `search` with globs.
#[test]
fn the_wave_b_tools_answer_through_the_hub() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
        let root = Root::new(b);
        settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        base_pass_done(b, &root, &proj).await;
        let a = call(
            &mut c,
            1,
            "mcp/session",
            json!({"agent": "s-b", "cwd": proj, "owner": std::process::id()}),
        );
        let sock = PathBuf::from(a["result"]["socket"].as_str().unwrap_or_else(|| panic!("{a}")));
        let stream = tokio::net::UnixStream::connect(sock.with_file_name("search.sock"))
            .await
            .unwrap();
        let (r, w) = stream.into_split();
        let client = mcp_on!(r, w);
        let ask = |tool: &'static str, a: Value| {
            let client = &client;
            async move {
                let r = client
                    .call_tool(CallToolRequestParams::new(tool).with_arguments(args(a)))
                    .await
                    .unwrap();
                (r.is_error == Some(true), text_of(&r))
            }
        };
        let (err, t) = ask("why", json!({"path": "src/widget.rs"})).await;
        assert!(!err && t.starts_with("src/widget.rs: indexed"), "{t}");
        let (err, t) = ask("symbol_at", json!({"file": "src/widget.rs", "line": 3})).await;
        assert!(!err && t == "src/widget.rs:3: make_widget\n", "{t}");
        let (err, t) = ask("scope_bases", json!({})).await;
        assert!(!err && t.starts_with("branch: "), "{t}");
        let (err, t) = ask("searches", json!({})).await;
        assert!(!err && t == "no recent searches\n", "{t}");
        let (err, t) = ask("searches", json!({"kind": "saved"})).await;
        assert!(!err && t == "no saved searches\n", "{t}");
        // a glob narrows the usages to the tests' files
        let (err, t) = ask(
            "find_usages",
            json!({"name": "make_widget", "include": ["tests/"]}),
        )
        .await;
        assert!(!err, "{t}");
        assert!(t.contains("tests/widget_test.rs"), "{t}");
        assert!(!t.contains("src/user.rs"), "{t}");
        // include and exclude on the exact group
        let (err, t) = ask(
            "search",
            json!({"query": "make_widget", "mode": "text", "include": ["src/"], "exclude": ["src/user.rs"]}),
        )
        .await;
        assert!(!err && t.contains("src/widget.rs\n"), "{t}");
        assert!(!t.contains("src/user.rs") && !t.contains("tests/"), "{t}");
        client.cancel().await.unwrap();
        hub.end(b);
    })).unwrap()
}

/// Pattern C (Task 36 Wave B). `search/query` in a worktree takes a git scope: `changed` is the worktree's new file and
/// nothing else, with and without a glob that keeps it; a glob that does not keep it leaves nothing; the ranked hits
/// are narrowed as well.
#[test]
fn a_git_scope_narrows_a_worktree_query() {
    saman::entry(|b| {
    let root = Root::new(b);
    let (_proj, wt) = project(b, &root, "proj");
    let (hub, mut c) = ready(b, &root);
    let mut id = 10;
    let paths = |a: &Value| -> Vec<String> {
        // an empty exact group is left out of the answer
        a["result"]["exact"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|h| h["path"].as_str().unwrap().to_string())
            .collect()
    };
    let a = skuld::wait_until(
        "the worktree's new file is searched",
        FAILED_AFTER.as_secs(),
        || {
            id += 1;
            let a = call(
                &mut c,
                id,
                "search/query",
                json!({"root": wt, "text": "make_widget", "mode": "text", "git_scope": "changed"}),
            );
            a["result"]["exact"]
                .as_array()
                .is_some_and(|x| !x.is_empty())
                .then_some(a)
        },
    );
    assert_eq!(paths(&a), ["src/branch.rs"], "{a}");
    let kept = call(
        &mut c,
        2,
        "search/query",
        json!({"root": wt, "text": "make_widget", "mode": "text", "git_scope": "changed", "include": ["src/"]}),
    );
    assert_eq!(paths(&kept), ["src/branch.rs"], "{kept}");
    let none = call(
        &mut c,
        3,
        "search/query",
        json!({"root": wt, "text": "make_widget", "mode": "text", "git_scope": "changed", "exclude": ["src/"]}),
    );
    assert_eq!(paths(&none), Vec::<String>::new(), "{none}");
    // without a scope the files of the base answer as well
    let all = call(
        &mut c,
        4,
        "search/query",
        json!({"root": wt, "text": "make_widget", "mode": "text"}),
    );
    assert!(paths(&all).len() > 1, "{all}");
    // a text question has no use for the number of chunks, so it does not go over the store for it
    assert_eq!(all["result"]["lag"]["chunks_total"], 0, "{all}");
    assert!(all["result"]["view"]["differing_files"].as_u64() > Some(0), "{all}");
    // the ranked hits: a keyword hit of a file outside the scope is left out
    let ranked = call(
        &mut c,
        5,
        "search/query",
        json!({"root": wt, "text": "branch_only", "git_scope": "changed", "exclude": ["src/branch.rs"]}),
    );
    let hits = ranked["result"]["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("{ranked}"));
    assert!(
        hits.iter().all(|h| h["path"] != "src/branch.rs"),
        "{ranked}"
    );
    // a base that is no branch is the caller's error
    let bad = call(
        &mut c,
        6,
        "search/query",
        json!({"root": wt, "text": "x", "git_scope": "branch", "git_base": "no-such-branch"}),
    );
    assert_eq!(bad["error"]["code"], "invalid-params", "{bad}");
    assert_eq!(bad["error"]["path"], "git_base", "{bad}");
    let stray = call(
        &mut c,
        7,
        "search/query",
        json!({"root": wt, "text": "x", "git_base": "main"}),
    );
    assert_eq!(stray["error"]["path"], "git_base", "{stray}");
    hub.end(b);
}).unwrap();
}

/// What a session's searches say of a file that its overlay changed: the exact hit and the definition are the overlay's and
/// say so, and no ranked hit gives the old text; the lag line names the file.
#[test]
fn a_session_search_names_the_overlay_and_never_ranks_a_changed_files_old_text() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        eitri::fs::create_dir_all(b, proj.join("src")).unwrap();
        eitri::replace_file(
            b,
            &proj.join("src/brand.rs"),
            b"pub fn brand_old_marker() -> u32 {\n    1\n}\n",
        )
        .unwrap();
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let session = "ext:claude:1-ab";
        let a = call(
            &mut c,
            1,
            "change/edit",
            json!({"root": proj, "session": session, "changes": [
                {"path": "src/brand.rs", "lines": "1-1", "new": "pub fn brand_new_marker() -> u32 {\n"}
            ]}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        let a = call(
            &mut c,
            2,
            "search/query",
            json!({"root": proj, "session": session, "text": "brand_old_marker", "mode": "auto"}),
        );
        let r = &a["result"];
        let paths = |v: &Value| -> Vec<String> {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h["path"].as_str().map(str::to_owned))
                .collect()
        };
        assert!(!paths(&r["hits"]).iter().any(|p| p == "src/brand.rs"), "{a}");
        assert!(
            r["lag_line"].as_str().unwrap_or_default().contains("src/brand.rs"),
            "{a}"
        );
        let a = call(
            &mut c,
            3,
            "search/query",
            json!({"root": proj, "session": session, "text": "brand_new_marker", "mode": "text"}),
        );
        assert_eq!(a["result"]["exact"][0]["source"], "overlay", "{a}");
        let a = call(
            &mut c,
            4,
            "search/symbols",
            json!({"root": proj, "session": session, "name": "brand_new_marker"}),
        );
        assert_eq!(a["result"]["symbols"][0]["source"], "overlay", "{a}");
        let a = call(
            &mut c,
            5,
            "search/outline",
            json!({"root": proj, "session": session, "path": "src/brand.rs"}),
        );
        assert_eq!(a["result"]["source"], "overlay", "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// The hook's question (`tx/holds`): is this file in an overlay of one of these processes of this agent kind?
#[test]
fn the_hub_says_that_an_overlay_holds_a_file_only_for_its_agents_process() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let a = call(
            &mut c,
            1,
            "change/edit",
            json!({"root": proj, "session": "ext:claude:4242-ab", "changes": [
                {"path": "src/fresh.rs", "create": true, "new": "pub fn f() {}\n"}
            ]}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        let mut held = |id: u64, file: &str, kind: &str, pid: u32| {
            let a = call(
                &mut c,
                id,
                "tx/holds",
                json!({"path": proj.join(file), "kind": kind, "pids": [1, pid]}),
            );
            a["result"]["held"].clone()
        };
        assert_eq!(held(2, "src/fresh.rs", "claude", 4242), json!(true));
        assert_eq!(held(3, "src/other.rs", "claude", 4242), json!(false));
        assert_eq!(held(4, "src/fresh.rs", "claude", 4243), json!(false));
        assert_eq!(held(5, "src/fresh.rs", "codex", 4242), json!(false));
        // a process id is matched whole: 424 is not 4242
        assert_eq!(held(6, "src/fresh.rs", "claude", 424), json!(false));
        hub.end(b);
    })
    .unwrap();
}

/// [D] A hub with no grammars said "no definitions" for a file full of them. Its answers say that it cannot know: the
/// outline names the language of its file alone, a name that is not found names every language that was not parsed, and a
/// read of a symbol says why there is none.
#[test]
fn a_hub_without_grammars_says_that_it_cannot_know() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let p = |s: &str| root.dir.path().join(s);
        let (lock, grammars) = (p("none.lock.toml"), p("none"));
        eitri::fs::write(b, &lock, "schema = 1\n").unwrap();
        eitri::fs::create_dir(b, &grammars).unwrap();
        root.extra = vec![
            ("DRGNX_PACK_LOCK".into(), lock.display().to_string()),
            ("DRGNX_PACK_GRAMMARS".into(), grammars.display().to_string()),
        ];
        let (proj, _wt) = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root);
        saman::Executor::new(2)
            .unwrap()
            .block_on(base_pass_done(b, &root, &proj));
        let a = complete(
            &mut c,
            "search/outline",
            &json!({"root": proj, "path": "src/widget.rs"}),
        );
        assert_eq!(
            a["result"]["fresh"]["view"]["lags"][0]["files"],
            json!(["rust"]),
            "{a}"
        );
        let text =
            kvedja::mcp::render_outline(&serde_json::from_value(a["result"].clone()).unwrap());
        assert!(
            text.starts_with("src/widget.rs (rust)\nnot known: this hub has no grammar for rust,"),
            "{text}"
        );
        let a = call(
            &mut c,
            2,
            "search/symbols",
            json!({"root": proj, "name": "make_widget"}),
        );
        let text =
            kvedja::mcp::render_symbols(&serde_json::from_value(a["result"].clone()).unwrap());
        assert!(!text.contains("no definitions"), "{text}");
        assert!(text.contains("no grammar for elisp, rust,"), "{text}");
        let a = call(
            &mut c,
            3,
            "search/read",
            json!({"root": proj, "symbol": "make_widget"}),
        );
        let said = a["error"].to_string();
        assert!(said.contains("this hub has no grammar for"), "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// An agent's `search` with no scope in a folder that has docs only gives the docs, not `no results`.
#[test]
fn a_path_with_only_docs_answers_with_no_scope() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let (proj, _wt) = project(b, &root, "proj");
            eitri::fs::create_dir_all(b, proj.join("docs/develop")).unwrap();
            eitri::fs::write(
                b,
                proj.join("docs/develop/sizes.md"),
                "# Sizes\n\nHow to give a widget its size.\n",
            )
            .unwrap();
            // docs outside the path that rank above the one inside it
            for i in 0..6 {
                eitri::fs::write(
                    b,
                    proj.join(format!("docs/a{i}.md")),
                    "# Widget\n\nwidget widget widget widget.\n",
                )
                .unwrap();
            }
            git(b, &proj, &["add", "-A"]);
            git(b, &proj, &["commit", "-q", "-m", "docs"]);
            let (hub, mut c) = ready(b, &root);
            base_pass_done(b, &root, &proj).await;
            let a = call(
                &mut c,
                1,
                "mcp/session",
                json!({"agent": "s-docs", "cwd": proj, "owner": std::process::id()}),
            );
            let sock = PathBuf::from(
                a["result"]["socket"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{a}")),
            );
            let stream = tokio::net::UnixStream::connect(sock.with_file_name("search.sock"))
                .await
                .unwrap();
            let (r, w) = stream.into_split();
            let client = mcp_on!(r, w);
            let r = client
                .call_tool(CallToolRequestParams::new("search").with_arguments(args(
                    json!({"query": "widget", "path": "docs/develop", "limit": 1}),
                )))
                .await
                .unwrap();
            let text = text_of(&r);
            assert!(
                text.contains("docs/develop/sizes.md") && text.contains("[docs]"),
                "{text}"
            );
            // the premise: with no path, the one best docs file is another one
            let r = client
                .call_tool(
                    CallToolRequestParams::new("search")
                        .with_arguments(args(json!({"query": "widget", "limit": 1}))),
                )
                .await
                .unwrap();
            let text = text_of(&r);
            // (its exact lines name every file with the word, this one too)
            let ranked: Vec<&str> = text.lines().filter(|l| l.contains("[docs]")).collect();
            assert!(
                !ranked.is_empty() && !ranked.iter().any(|l| l.starts_with("docs/develop/")),
                "{text}"
            );
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap();
}
