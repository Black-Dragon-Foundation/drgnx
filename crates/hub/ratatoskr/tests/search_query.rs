//! The query through the real hub: the `search/*` methods, the MCP `search` tool on a session's `search.sock`, and the
//! built-in model answering for real (read-only model volume, `DRGNX_TEST_MODELS`; the test fails when it is unset).
//!
//! test-pattern: pure (D) for the registry; handshake (C) for the rest: the hub answers a ping when it is ready, a
//! session's socket is there when `mcp/session` has answered, and an index's progress is read from `search/status`
//! until the condition holds (`skuld::wait_until`, whose deadline only bounds a failure).

use crate::support;

use muninn::search::project::REQUEST_KEYS;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation, ProtocolVersion,
};
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use support::{Client, FAILED_AFTER, Hub, Root, SETTLED_AFTER, wait_with_hub};

/// The built-in model, as the wire names it: by its fingerprint (the label is `hrafn_embed::default_model().id`).
fn model() -> String {
    muninn::search::builtin_identity(hrafn_embed::default_model())
        .fp
        .hex()
}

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

/// A git repository at DIR holding FILES.
fn repo(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)]) {
    eitri::fs::create_dir_all(b, dir).unwrap();
    git(b, dir, &["init", "-q"]);
    for (p, text) in files {
        let f = dir.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::fs::write(b, f, text).unwrap();
    }
    git(b, dir, &["add", "-A"]);
    git(b, dir, &["commit", "-q", "-m", "one"]);
}

/// Ten files, one definition each, on ten different subjects.
const TOPICS: &[(&str, &str, &str)] = &[
    (
        "core/timer.el",
        "drgnx-timer-fire",
        "Run the timer when its time has come and it is due.",
    ),
    (
        "core/hub.el",
        "drgnx-hub-call",
        "Send a method and its parameters to the hub and return its answer.",
    ),
    (
        "core/embed.el",
        "drgnx-embed-texts",
        "Make vectors of the texts through the embedding provider.",
    ),
    (
        "core/json.el",
        "drgnx-json-parse",
        "Parse a JSON string into lists and hash tables.",
    ),
    (
        "core/buffer.el",
        "drgnx-buffer-kill",
        "Kill the buffer and ask before throwing away unsaved changes.",
    ),
    (
        "core/window.el",
        "drgnx-window-split",
        "Split the selected window in two halves side by side.",
    ),
    (
        "core/blame.el",
        "drgnx-git-blame",
        "Show which commit and author last changed each line of the file.",
    ),
    (
        "core/sandbox.el",
        "drgnx-sandbox-run",
        "Run a command inside the sandbox with no network and a read-only home.",
    ),
    (
        "core/keys.el",
        "drgnx-keymap-bind",
        "Bind a key sequence to a command in the keymap.",
    ),
    (
        "core/theme.el",
        "drgnx-theme-load",
        "Load the colour theme and apply its faces to every frame.",
    ),
];

fn topic_files() -> Vec<(String, String)> {
    TOPICS
        .iter()
        .map(|(path, name, doc)| {
            (
                path.to_string(),
                format!(
                    ";;; {path} --- {name}\n\n(defun {name} (arg)\n  \"{doc}\"\n  (ignore arg))\n"
                ),
            )
        })
        .collect()
}

/// A project at `<home>/NAME` of the topic files.
fn project(b: &saman::Blocking, root: &Root, name: &str) -> PathBuf {
    let dir = root.dir.path().join("h").join(name);
    let files = topic_files();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    repo(b, &dir, &refs);
    dir
}

/// The hub's `settings.toml`.
fn settings(b: &saman::Blocking, root: &Root, body: &str) {
    let dir = root.dir.path().join("h/c");
    eitri::fs::create_dir_all(b, &dir).unwrap();
    eitri::fs::write(b, dir.join("settings.toml"), format!("{body}\n")).unwrap();
}

fn ready(b: &saman::Blocking, root: &Root, n: usize) -> (Hub, Client) {
    let mut hub = Hub::start(b, root, n);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    (hub, c)
}

fn call(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    let (a, _) = c.answer(id);
    a
}

fn session(c: &mut Client, id: u64, cwd: &Path) -> (String, PathBuf) {
    let a = call(
        c,
        id,
        "mcp/session",
        json!({"agent": "s-search", "cwd": cwd, "owner": std::process::id()}),
    );
    let sock = PathBuf::from(
        a["result"]["socket"]
            .as_str()
            .unwrap_or_else(|| panic!("{a}")),
    );
    (a["result"]["sid"].as_str().unwrap().to_string(), sock)
}

/// Waits until the hub's index of the project at PROJ has its first pass (the base answers and nothing lags): a tool asked
/// before that says "not known" and "the base's pass has not ended", which is the index's state, not the tool's answer.
pub(crate) fn base_built(c: &mut Client, proj: &Path, text: &str) {
    let mut id = 500;
    skuld::wait_until(
        "the project's base is built",
        FAILED_AFTER.as_secs(),
        || {
            id += 1;
            let a = call(
                c,
                id,
                "search/query",
                json!({"root": proj, "text": text, "scope": "all"}),
            );
            let view = &a["result"]["view"];
            (view["lags"].is_null()
                && a["result"]["hits"]
                    .as_array()
                    .is_some_and(|h| !h.is_empty()))
            .then_some(())
        },
    );
}

/// An MCP client on the socket SOCKET.
macro_rules! mcp {
    ($socket:expr) => {{
        let stream = tokio::net::UnixStream::connect($socket).await.unwrap();
        let (r, w) = stream.into_split();
        ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("search-test", "0"),
        )
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
        .serve_with_lifecycle((r, w), ClientLifecycleMode::Initialize)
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

/// Pattern D. An agent has no way into `search/*`: every method is the user's, and an agent's only door is the MCP tool.
#[test]
fn agent_class_reaches_no_search_method() {
    use runstav::registry::{Class, find};
    for m in [
        "search/query",
        "search/status",
        "search/index",
        "search/embedders",
        "search/model-download",
        "search/model-import",
        "search/typing",
    ] {
        let method = find(m).unwrap_or_else(|| panic!("{m} is not in the registry"));
        assert_eq!(method.classes, &[Class::User], "{m}");
    }
}

/// Pattern C. The tool answers a name with its definition and ends with the lag line; with no model it says so, and
/// never waits for a download.
#[test]
fn mcp_search_answers_with_lag_line() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let proj = project(b, &root, "proj");
            let (hub, mut c) = ready(b, &root, 1);
            let (_sid, sock) = session(&mut c, 1, &proj);
            base_built(&mut c, &proj, "drgnx-hub-call");
            let search_sock = sock.with_file_name("search.sock");
            assert!(
                eitri::fs::present_async(&search_sock).await,
                "{}",
                search_sock.display()
            );
            let client = mcp!(&search_sock);
            let tools = client.list_all_tools().await.unwrap();
            assert_eq!(
                tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
                [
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
                    "why"
                ]
            );
            let r = client
                .call_tool(
                    CallToolRequestParams::new("search")
                        .with_arguments(args(json!({"query": "drgnx-hub-call"}))),
                )
                .await
                .unwrap();
            assert_ne!(r.is_error, Some(true), "{}", text_of(&r));
            let text = text_of(&r);
            assert!(text.starts_with("core/hub.el\n"), "{text}");
            let last = text.trim_end().lines().last().unwrap();
            assert!(
                last.starts_with(
                    "vectors: not used (the engine waits: the engine is not installed"
                ),
                "{last}"
            );
            assert!(!last.contains("results are current"), "{last}");
            assert!(
                !text.contains("; exact"),
                "a normal answer has no view line: {text}"
            );
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// B1. A text question asks for no vectors: its answer has no vectors line (it was never "not used"), and `path` narrows
/// it to a folder. A question that did ask says why it has no vectors, never a guess.
#[test]
fn mcp_text_search_prints_no_vectors_line_and_takes_a_path() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let proj = project(b, &root, "proj");
            let (hub, mut c) = ready(b, &root, 1);
            let (_sid, sock) = session(&mut c, 1, &proj);
            base_built(&mut c, &proj, "drgnx-hub-call");
            let search_sock = sock.with_file_name("search.sock");
            let client = mcp!(&search_sock);
            let ask = |a: Value| CallToolRequestParams::new("search").with_arguments(args(a));
            let r = client
                .call_tool(ask(json!({"query": "drgnx-hub-call", "mode": "text"})))
                .await
                .unwrap();
            assert_ne!(r.is_error, Some(true), "{}", text_of(&r));
            let text = text_of(&r);
            assert!(text.starts_with("core/hub.el\n"), "{text}");
            assert!(!text.contains("vectors:"), "{text}");
            assert!(!text.contains("no embedding model answered"), "{text}");
            // a folder with no match: no results; the folder that holds it: found
            let r = client
                .call_tool(ask(
                    json!({"query": "drgnx-hub-call", "mode": "text", "path": "tests"}),
                ))
                .await
                .unwrap();
            assert_ne!(r.is_error, Some(true), "{}", text_of(&r));
            // the project has no such folder: the answer says that, not "no results"
            assert!(
                text_of(&r).starts_with("no file of the index matches"),
                "{}",
                text_of(&r)
            );
            let r = client
                .call_tool(ask(
                    json!({"query": "drgnx-hub-call", "mode": "text", "path": "core"}),
                ))
                .await
                .unwrap();
            assert_ne!(r.is_error, Some(true), "{}", text_of(&r));
            assert!(text_of(&r).starts_with("core/hub.el\n"), "{}", text_of(&r));
            // the auto mode names its reason, whichever it is
            let r = client
                .call_tool(ask(json!({"query": "drgnx-hub-call"})))
                .await
                .unwrap();
            let text = text_of(&r);
            let last = text.trim_end().lines().last().unwrap();
            assert!(
                last.starts_with("vectors:") && !last.contains("no embedding model answered"),
                "{last}"
            );
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C. The tool is pinned to the session's working folder: a name that only another project has finds nothing, and
/// the tool takes no root of its own.
#[test]
fn mcp_search_is_pinned_to_the_jobs_root() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
    let root = Root::new(b);
    settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
    let mine = project(b, &root, "mine");
    let other = root.dir.path().join("h/other");
    repo(b,
        &other,
        &[(
            "core/secret.el",
            ";;; secret.el\n\n(defun other-only-function (x)\n  \"Only the other project has this.\"\n  x)\n",
        )],
    );
    let (hub, mut c) = ready(b, &root, 1);
    let (_sid, sock) = session(&mut c, 1, &mine);
    base_built(&mut c, &mine, "drgnx-timer-fire");
    let client = mcp!(&sock.with_file_name("search.sock"));
    let tools = client.list_all_tools().await.unwrap();
    let search = tools.iter().find(|t| t.name == "search").unwrap();
    let schema = serde_json::to_value(&search.input_schema).unwrap();
    let keys: Vec<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    // query, scope, k, worktree, the exact modes' mode, case, word, include_ignored and lang, and since Task 36 base,
    // include, exclude, git_scope and git_base, since B1 path, then any, answer and handles, then text
    assert_eq!(keys.len(), 19, "{schema}");
    assert!(
        !keys.contains(&"root") && keys.contains(&"path"),
        "{schema}"
    );
    let r = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(json!({"query": "other-only-function"}))),
        )
        .await
        .unwrap();
    assert!(!text_of(&r).contains("secret.el"), "{}", text_of(&r));
    let mine_hit = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(json!({"query": "drgnx-timer-fire"}))),
        )
        .await
        .unwrap();
    assert!(
        text_of(&mine_hit).starts_with("core/timer.el\n"),
        "{}",
        text_of(&mine_hit)
    );
    // a root argument is refused, with its path
    let refused = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(json!({"query": "x", "root": other.to_string_lossy()}))),
        )
        .await
        .unwrap();
    assert_eq!(refused.is_error, Some(true));
    assert!(
        text_of(&refused).starts_with("root: "),
        "{}",
        text_of(&refused)
    );
    client.cancel().await.unwrap();
    hub.end(b);
})).unwrap()
}

/// Pattern C. The session has the search server from `mcp/session` on, and when the hub stops and starts again it is bound
/// again at the same path and answers.
#[test]
fn session_gets_the_search_server_and_keeps_it_over_a_restart() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let proj = project(b, &root, "proj");
            let (mut hub, mut c) = ready(b, &root, 1);
            let (_sid, sock) = session(&mut c, 1, &proj);
            let search_sock = sock.with_file_name("search.sock");
            assert!(eitri::fs::present_async(&search_sock).await);
            drop(c);
            hub.term();
            assert!(hub.wait_exit(b).success());
            assert!(
                !eitri::fs::present_async(&search_sock).await,
                "a stop unbinds the socket"
            );
            let mut second = Hub::start(b, &root, 2);
            second.wait_ready(b, &root.socket(b));
            skuld::wait_until(
                "the session's search.sock is bound again",
                FAILED_AFTER.as_secs(),
                || eitri::fs::present(b, &search_sock).then_some(()),
            );
            let mut c = Client::open(b, &root.socket(b));
            c.hello(b, &root.socket(b));
            base_built(&mut c, &proj, "drgnx-json-parse");
            let client = mcp!(&search_sock);
            let r = client
                .call_tool(
                    CallToolRequestParams::new("search")
                        .with_arguments(args(json!({"query": "drgnx-json-parse"}))),
                )
                .await
                .unwrap();
            assert!(text_of(&r).starts_with("core/json.el\n"), "{}", text_of(&r));
            client.cancel().await.unwrap();
            second.end(b);
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C. With `search` not in `agents.mcp` (the default is the coordination tools alone), the session has no
/// search socket, so the agent's MCP servers do not list one.
#[test]
fn agents_mcp_without_search_leaves_it_out() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            let proj = project(b, &root, "proj");
            let (hub, mut c) = ready(b, &root, 1);
            let (_sid, sock) = session(&mut c, 1, &proj);
            assert!(
                eitri::fs::present_async(&sock).await,
                "the coordination tools are there"
            );
            assert!(!eitri::fs::present_async(&sock.with_file_name("search.sock")).await);
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C. The editor's typing signal holds the vectors back between requests: tier 2 (the real built-in model, on
/// the CPU path, with more keys than one request holds) is seen waiting while chunks still lack vectors.
#[test]
fn typing_method_holds_tier2() {
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        let mut status = |c: &mut Client| {
            id += 1;
            call(c, id, "search/status", json!({"root": proj}))["result"].clone()
        };
        // a request is in flight or about to be, and it is not the last: more keys lack vectors than one request holds
        skuld::wait_until("tier 2 is running", FAILED_AFTER.as_secs() * 6, || {
            let s = status(&mut c);
            (s["tier2"] == "running"
                && s["lag"]["chunks_behind"].as_u64().unwrap_or(0) > u64::from(REQUEST_KEYS))
            .then_some(())
        });
        let typed = call(&mut c, 900, "search/typing", json!({}));
        assert_eq!(typed["result"], json!({}), "{typed}");
        // typing holds the next request: tier 2 reaches `typing` with chunks still lacking vectors (or, on a machine slow
        // enough that the hold ended inside that request, is already idle with none lacking)
        let s = skuld::wait_until(
            "tier 2 holds or is done",
            FAILED_AFTER.as_secs() * 6,
            || {
                let s = status(&mut c);
                (s["tier2"] == "typing" || s["tier2"] == "idle").then_some(s)
            },
        );
        if s["tier2"] == "typing" {
            assert!(s["lag"]["chunks_behind"].as_u64().unwrap() > 0, "{s}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The hub tests run on a stand-in machine (`DRGNX_TEST_POWER_ROOT`, `support::Root`), never on the build
/// machine's own disk, battery or load: a stand-in disk with 1 GB free of 2 TB is under the disk floor, and tier 2 says so.
/// (A full desktop disk paused tier 2 in five tests at once, 2026-11-24, because the hub read the real one.)
#[test]
fn a_full_stand_in_disk_holds_tier2_at_the_disk_floor() {
    saman::entry(|b| {
        let root = Root::new(b);
        // a source to hold: the default `embed` chain names only the engine, so with nothing installed tier 2 has no
        // source and ends idle before it reads the disk
        eitri::fs::write(
            b,
            root.dir.path().join("q/statvfs"),
            "1000000000 2199023255552\n",
        )
        .unwrap();
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        skuld::wait_until(
            "tier 2 waits for disk space",
            FAILED_AFTER.as_secs() * 6,
            || {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}));
                (s["result"]["tier2"] == "disk-floor").then_some(())
            },
        );
        hub.end(b);
    })
    .unwrap();
}

/// Task bl-rymk9: a file that its grammar could not cut stands in the index's status with its reason.
#[test]
fn a_refused_file_stands_in_the_status_with_its_reason() {
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = root.dir.path().join("proj");
        let hostile = "(".repeat(2000);
        repo(
            b,
            &proj,
            &[
                ("bad.c", &hostile),
                ("ok.c", "int main(void) { return 0; }\n"),
            ],
        );
        let (hub, mut c) = ready(b, &root, 1);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        let errors = skuld::wait_until(
            "the status names the refused file",
            FAILED_AFTER.as_secs() * 6,
            || {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}));
                let errors = s["result"]["coverage_errors"].to_string();
                errors.contains("bad.c").then_some(errors)
            },
        );
        assert!(
            errors.contains("bad.c reads as text: its tree is not shaped like code"),
            "{errors}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. Hrafn Task 34 through the hub: tier 2 is held (the stand-in disk is under its floor), so only the query
/// embeds an edit, within `search.fresh-ms`. The edit has more chunks than one query embeds (32), so however fast the
/// model is, the first answer that has the edit leaves some, and the lag line names the chunks newer than the vectors.
#[test]
fn a_query_names_the_edits_it_could_not_embed_in_time() {
    saman::entry(|b| {
        let root = Root::new(b);
        eitri::fs::write(
            b,
            root.dir.path().join("q/statvfs"),
            "1000000000 2199023255552\n",
        )
        .unwrap();
        settings(b, &root, "[search]\nfresh-ms = 1");
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        skuld::wait_until(
            "tier 1 built, tier 2 held",
            FAILED_AFTER.as_secs() * 6,
            || {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}));
                (s["result"]["tier2"] == "disk-floor").then_some(())
            },
        );
        let mut text = eitri::fs::read_to_string(b, proj.join("core/timer.el")).unwrap();
        text.push_str(
            "\n(defun drgnx-suitcase-pack ()\n  \"Pack the suitcase for the trip.\"\n  nil)\n",
        );
        let words = "word ".repeat(250);
        for i in 0..60 {
            text.push_str(&format!(
                "\n(defun suitcase-{i} ()\n  \"Number {i}: {words}\"\n  {i})\n"
            ));
        }
        eitri::fs::write(b, proj.join("core/timer.el"), text).unwrap();
        let a = skuld::wait_until(
            "the edit is searched, its vector named as behind",
            FAILED_AFTER.as_secs() * 6,
            || {
                id += 1;
                let a = call(
                    &mut c,
                    id,
                    "search/query",
                    json!({"root": proj, "text": "drgnx-suitcase-pack"}),
                );
                let found = a["result"]["hits"]
                    .as_array()
                    .is_some_and(|h| h.iter().any(|h| h["path"] == "core/timer.el"));
                (found
                    && a["result"]["lag_line"]
                        .as_str()
                        .is_some_and(|l| l.contains("newer than the vectors")))
                .then_some(a)
            },
        );
        assert!(a["result"]["model"].is_string(), "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// A wait that is not met fails with its own text, which names the last answer and the hub's stderr: nextest's kill
/// (the end of a test that waits past its limit) prints neither.
#[test]
fn a_missed_wait_fails_with_the_last_answer_and_the_hubs_stderr() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, _c) = ready(b, &root, 1);
        let missed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wait_with_hub(&hub, b, "a thing that never comes", 1, |last| {
                *last = "LAST-ANSWER".into();
                None::<()>
            })
        }));
        let text = missed
            .err()
            .and_then(|p| p.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        assert!(
            text.contains("LAST-ANSWER") && text.contains("the hub's stderr"),
            "{text}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. With the default settings, whose `embed` role names the TEI server at 127.0.0.1:8080 (nothing serves it
/// in the test's container), tier 2 ends `idle` once the built-in model has every chunk's vector: a server that does
/// not answer is not one of its embedders, so it neither gets a request nor marks tier 2 failed.
#[test]
fn tier2_is_idle_when_the_default_server_does_not_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        let s = wait_with_hub(
            &hub,
            b,
            "every chunk has its vector and tier 2 has settled",
            SETTLED_AFTER,
            |last| {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}))["result"].clone();
                *last = s.to_string();
                (s["lag"]["chunks_behind"] == 0
                    && s["lag"]["chunks_total"].as_u64() > Some(0)
                    && (s["tier2"] == "idle" || s["tier2"] == "failed"))
                    .then_some(s)
            },
        );
        assert_eq!(s["tier2"], "idle", "{s}");
        hub.end(b);
    })
    .unwrap();
}

/// The local engine's files in ROOT's cache, put there by hand (no install row), its `llama-server` only marking that it
/// ran (in the file it gives back): the GGUF at its size (sparse) and the engine folder with its marker.
fn plant_engine(b: &saman::Blocking, root: &Root) -> PathBuf {
    use muninn::search::engine_install;
    let cache = root.dir.path().join("h/xk/drgnx");
    let gguf = hrafn_embed::default_gguf();
    let file = engine_install::gguf_path(&cache.join("models"), gguf);
    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
    eitri::create_exclusive(b, &file, 0o666)
        .map_err(std::io::Error::from)
        .unwrap()
        .set_len(gguf.bytes)
        .unwrap();
    let asset = hrafn_embed::engine_here().expect("an engine for this machine");
    let dir = engine_install::dir_for(&cache, asset);
    let exe = dir.join("bin").join(asset.binary);
    eitri::fs::create_dir_all(b, exe.parent().unwrap()).unwrap();
    let ran = root.dir.path().join("engine-ran");
    eitri::fs::write(
        b,
        &exe,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", ran.display()),
    )
    .unwrap();
    eitri::fs::set_permissions(b, &exe, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    eitri::fs::write(b, dir.join(engine_install::MARKER), asset.sha256).unwrap();
    ran
}

/// Pattern C. With the shipped `embed` role (the engine) and the engine's files in place but neither an install nor a
/// consent, the engine is never started: tier 2 runs on the built-in model and settles idle.
#[test]
fn engine_not_started_without_consent() {
    saman::entry(|b| {
        let root = Root::new(b);
        let ran = plant_engine(b, &root);
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        let started = call(&mut c, 1, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 1;
        let s = wait_with_hub(
            &hub,
            b,
            "every chunk has its vector and tier 2 has settled",
            SETTLED_AFTER,
            |last| {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}))["result"].clone();
                *last = s.to_string();
                (s["lag"]["chunks_behind"] == 0
                    && s["lag"]["chunks_total"].as_u64() > Some(0)
                    && (s["tier2"] == "idle" || s["tier2"] == "failed"))
                    .then_some(s)
            },
        );
        assert_eq!(s["tier2"], "idle", "{s}");
        assert_eq!(
            s["lag"]["model"],
            model(),
            "the built-in model's vectors: {s}"
        );
        id += 1;
        let a = call(
            &mut c,
            id,
            "search/query",
            json!({"root": proj, "text": "divide the window", "k": 5}),
        );
        assert_eq!(a["result"]["model"], model(), "{a}");
        assert!(
            !eitri::fs::present(b, &ran),
            "the engine never ran: {:?}",
            eitri::fs::read_to_string(b, &ran)
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern D. The podman wizard is gone: its three methods are unknown to the hub.
#[test]
fn server_methods_are_gone() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, mut c) = ready(b, &root, 1);
        for (id, m) in [
            (1, "search/server-plan"),
            (2, "search/server-start"),
            (3, "search/server-stop"),
        ] {
            let a = call(&mut c, id, m, json!({"kind": "tei"}));
            assert_eq!(a["error"]["code"], "no-method", "{m}: {a}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. With the real built-in model, each of ten questions finds its file in the top five, and the answer says the
/// model took part.
#[test]
fn end_to_end_builtin_top5() {
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = project(b, &root, "proj");
        let (hub, mut c) = ready(b, &root, 1);
        c.import_builtin(800);
        assert_eq!(
            call(&mut c, 1, "search/index", json!({"root": proj}))["result"]["started"],
            true
        );
        let mut id = 1;
        wait_with_hub(
            &hub,
            b,
            "every chunk has its vector",
            SETTLED_AFTER,
            |last| {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}));
                *last = s.to_string();
                let lag = &s["result"]["lag"];
                (lag["model"] == model()
                    && lag["chunks_behind"] == 0
                    && lag["chunks_total"].as_u64() > Some(0))
                .then_some(())
            },
        );
        let questions = [
            ("when does a timer run", "core/timer.el"),
            ("send a request to the hub", "core/hub.el"),
            ("turn texts into vectors", "core/embed.el"),
            ("read a JSON document", "core/json.el"),
            ("close a buffer without losing edits", "core/buffer.el"),
            ("divide the window", "core/window.el"),
            ("who wrote this line", "core/blame.el"),
            ("run a command isolated from the network", "core/sandbox.el"),
            ("assign a shortcut to a command", "core/keys.el"),
            ("change the colours of the editor", "core/theme.el"),
        ];
        for (q, want) in questions {
            id += 1;
            let a = call(
                &mut c,
                id,
                "search/query",
                json!({"root": proj, "text": q, "k": 5}),
            );
            assert_eq!(a["result"]["model"], model(), "{q}: {a}");
            assert_eq!(
                a["result"]["label"],
                hrafn_embed::default_model().id,
                "{q}: {a}"
            );
            let paths: Vec<&str> = a["result"]["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["path"].as_str().unwrap())
                .collect();
            assert!(paths.contains(&want), "{q}: {want} not in {paths:?}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// The project `proj` and a linked worktree of it, `proj-wt` on branch `topic`, where `core/branch.el` is new and
/// untracked.
fn project_with_tree(b: &saman::Blocking, root: &Root) -> (PathBuf, PathBuf) {
    let proj = project(b, root, "proj");
    let wt = root.dir.path().join("h/proj-wt");
    git(
        b,
        &proj,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    eitri::fs::write(
        b,
        wt.join("core/branch.el"),
        ";;; branch.el\n\n(defun drgnx-branch-only (x)\n  \"Only the branch has this.\"\n  x)\n",
    )
    .unwrap();
    (proj, wt)
}

/// `search/query` about ROOT, with EXTRA parameters.
fn query(c: &mut Client, id: u64, root: &Path, extra: Value) -> Value {
    let mut p = json!({"root": root, "text": "drgnx-branch-only", "scope": "all"});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    call(c, id, "search/query", p)
}

/// The worktree's answer once its overlay is seeded (watched, or unwatched where the budget is spent) and nothing lags:
/// an answer over a base that is not built yet is live and says `base-pass`, so it is not the one the tests compare.
fn seeded_answer(c: &mut Client, wt: &Path) -> Value {
    let mut id = 100;
    skuld::wait_until(
        "the worktree's view is seeded and exact",
        FAILED_AFTER.as_secs(),
        || {
            id += 1;
            let a = query(c, id, wt, json!({}));
            let view = &a["result"]["view"];
            let state = view["state"].clone();
            ((state == "live" || state == "unwatched") && view["lags"].is_null()).then_some(a)
        },
    )
}

fn hit_paths(a: &Value) -> Vec<String> {
    a["result"]["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("{a}"))
        .iter()
        .map(|h| h["path"].as_str().unwrap().to_string())
        .collect()
}

/// Pattern C (conformance `search/query-worktree`). A query whose root is a linked worktree answers from that tree's
/// view: `view` names the worktree, its state and how many files differ, the lag line says so, and the tree's own file
/// is found; `base: true` asks for the base, which has no such file.
#[test]
fn query_in_a_worktree_answers_from_its_view() {
    saman::entry(|b2| {
        let root = Root::new(b2);
        let (proj, wt) = project_with_tree(b2, &root);
        let (hub, mut c) = ready(b2, &root, 1);
        let first = query(&mut c, 1, &wt, json!({}));
        assert!(first["result"]["view"]["worktree"].is_string(), "{first}");
        let a = seeded_answer(&mut c, &wt);
        let view = &a["result"]["view"];
        assert_eq!(view["differing_files"], 1, "{a}");
        assert_eq!(
            hit_paths(&a).first().map(String::as_str),
            Some("core/branch.el"),
            "{a}"
        );
        // nothing lags: the view carries no lag, and its line (printed by every tool) says "exact"
        assert!(view["lags"].is_null(), "{a}");
        assert!(view["at"].is_string(), "the commit the rows are of: {a}");
        for (id, b) in [
            (2, query(&mut c, 2, &wt, json!({"base": true}))),
            (3, query(&mut c, 3, &proj, json!({}))),
        ] {
            assert_eq!(b["result"]["view"]["state"], "base", "{id}: {b}");
            assert!(b["result"]["view"].get("worktree").is_none(), "{id}: {b}");
            assert!(
                !hit_paths(&b).contains(&"core/branch.el".to_string()),
                "{id}: {b}"
            );
        }
        hub.end(b2);
    })
    .unwrap();
}

/// Pattern C (conformance `search/status-trees`). `search/status` lists the project's worktree overlays and the watch
/// budget.
#[test]
fn status_lists_the_trees() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, wt) = project_with_tree(b, &root);
        let (hub, mut c) = ready(b, &root, 1);
        seeded_answer(&mut c, &wt);
        let s = call(&mut c, 2, "search/status", json!({"root": proj}));
        let trees = s["result"]["trees"]
            .as_array()
            .unwrap_or_else(|| panic!("{s}"));
        assert_eq!(trees.len(), 1, "{s}");
        let t = &trees[0];
        assert!(t["worktree"].is_string(), "{s}");
        // the tree's true path: a temp root reached through a link (macOS's /var) is listed as /private/var
        let true_root = eitri::fs::canonicalize(b, &wt).unwrap();
        assert_eq!(t["root"], true_root.to_str().unwrap(), "{s}");
        assert_eq!(t["door"], "cli", "{s}");
        assert_eq!(t["differing_files"], 1, "{s}");
        assert!(t["watched"].is_boolean(), "{s}");
        assert!(t["state"].is_string(), "{s}");
        let w = &s["result"]["watch"];
        for k in ["used", "unwatched"] {
            assert!(w[k].is_u64(), "{k}: {s}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// One MCP tool call: whether it failed, and its text.
macro_rules! tool {
    ($client:expr, $name:expr, $args:expr) => {{
        let r = $client
            .call_tool(CallToolRequestParams::new($name).with_arguments(args($args)))
            .await
            .unwrap();
        (r.is_error == Some(true), text_of(&r))
    }};
}

/// Pattern C (conformance `search/mcp-worktree-view`). The tools take the agent's own worktree: the question is
/// answered from that worktree's view (its new file is found, a base file it deleted is not), and the lag line says so.
#[test]
fn an_mcp_query_with_a_worktree_answers_from_its_view() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let (proj, wt) = project_with_tree(b, &root);
            eitri::fs::remove_file_async(wt.join("core/hub.el"))
                .await
                .unwrap();
            let (hub, mut c) = ready(b, &root, 1);
            seeded_answer(&mut c, &wt);
            let (_sid, sock) = session(&mut c, 1, &proj);
            let client = mcp!(&sock.with_file_name("search.sock"));
            let wt = wt.to_string_lossy().into_owned();
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "drgnx-branch-only", "scope": "all", "worktree": wt})
            );
            assert!(!failed, "{text}");
            assert!(text.starts_with("core/branch.el\n"), "{text}");
            // nothing lags, so the answer has no view line; the file of the branch shows which checkout answered
            assert!(!text.contains("differ from the base"), "{text}");
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "drgnx-hub-call", "worktree": wt})
            );
            assert!(!failed, "{text}");
            assert!(!text.contains("core/hub.el"), "{text}");
            let (failed, text) = tool!(
                client,
                "symbols",
                json!({"name": "drgnx-branch-only", "worktree": wt})
            );
            assert!(!failed, "{text}");
            assert!(text.contains("core/branch.el"), "{text}");
            assert!(!text.contains("differ from the base"), "{text}");
            let (failed, text) = tool!(
                client,
                "outline",
                json!({"path": "core/branch.el", "worktree": wt})
            );
            assert!(!failed, "{text}");
            assert!(text.contains("drgnx-branch-only"), "{text}");
            let (failed, text) = tool!(
                client,
                "find_usages",
                json!({"name": "drgnx-branch-only", "worktree": wt})
            );
            assert!(!failed, "{text}");
            assert!(!text.contains("differ from the base"), "{text}");
            let (failed, text) = tool!(client, "repo_map", json!({"worktree": wt}));
            assert!(!failed, "{text}");
            assert!(!text.contains("differ from the base"), "{text}");
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C (conformance `search/mcp-worktree-view`). A `worktree` that `git worktree list` of the pinned root does not
/// name is refused with the rule: another repository, a plain folder, a path with `..`, a relative path. An agent still
/// cannot ask about another project.
#[test]
fn an_mcp_worktree_outside_the_repository_is_refused() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
        let root = Root::new(b);
        settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
        let (proj, wt) = project_with_tree(b, &root);
        let other = root.dir.path().join("h/other");
        repo(b,
            &other,
            &[(
                "core/secret.el",
                ";;; secret.el\n\n(defun other-only-function (x)\n  \"Only the other project has this.\"\n  x)\n",
            )],
        );
        let plain = root.dir.path().join("h/plain");
        eitri::fs::create_dir_all_async(&plain).await.unwrap();
        let (hub, mut c) = ready(b, &root, 1);
        let (_sid, sock) = session(&mut c, 1, &proj);
        let client = mcp!(&sock.with_file_name("search.sock"));
        let dotdot = format!("{}/../proj-wt", proj.display());
        for bad in [
            other.to_string_lossy().into_owned(),
            plain.to_string_lossy().into_owned(),
            dotdot,
            "proj-none".to_string(),
            wt.join("nope").to_string_lossy().into_owned(),
        ] {
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "other-only-function", "worktree": bad})
            );
            assert!(failed, "{bad}: {text}");
            assert!(
                (text.starts_with("worktree: ") && text.contains("git worktree list"))
                    || text.contains("no checkout is named"),
                "{bad}: {text}"
            );
            assert!(!text.contains("secret.el"), "{bad}: {text}");
        }
        let (failed, text) = tool!(
            client,
            "outline",
            json!({"path": "core/secret.el", "worktree": other.to_string_lossy()})
        );
        assert!(failed && text.contains("git worktree list"), "{text}");
        client.cancel().await.unwrap();
        hub.end(b);
    })).unwrap()
}

/// Pattern C. Without `worktree` the tools answer as before: from the pinned root's own view, so the worktree's new
/// file is not found and the lag line names no worktree.
#[test]
fn an_mcp_query_without_a_worktree_answers_as_before() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let (proj, wt) = project_with_tree(b, &root);
            let (hub, mut c) = ready(b, &root, 1);
            seeded_answer(&mut c, &wt);
            let (_sid, sock) = session(&mut c, 1, &proj);
            let client = mcp!(&sock.with_file_name("search.sock"));
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "drgnx-branch-only", "scope": "all"})
            );
            assert!(!failed, "{text}");
            assert!(!text.contains("core/branch.el"), "{text}");
            assert!(!text.contains("worktree:"), "{text}");
            let (failed, text) = tool!(client, "search", json!({"query": "drgnx-hub-call"}));
            assert!(!failed, "{text}");
            assert!(text.starts_with("core/hub.el\n"), "{text}");
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C (h6 T5). A query whose text is a path the view holds answers that file first (the repo's `docs/index.md`
/// was ranked out by vector noise before).
#[test]
fn a_path_query_answers_that_file_first() {
    saman::entry(|b| {
        let root = Root::new(b);
        let dir = root.dir.path().join("h/proj");
        let mut files = topic_files();
        files.push((
            "docs/index.md".into(),
            "# The documentation\n\n## Goals\n".into(),
        ));
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        repo(b, &dir, &refs);
        let (hub, mut c) = ready(b, &root, 1);
        base_built(&mut c, &dir, "documentation");
        let a = call(
            &mut c,
            1,
            "search/query",
            json!({"root": dir, "text": "docs/index.md", "scope": "all"}),
        );
        assert_eq!(
            hit_paths(&a).first().map(String::as_str),
            Some("docs/index.md"),
            "{a}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C (h6 T1, T5). Every answer says its epoch and whether it is complete: it is complete exactly when its view
/// names no lag (a worktree's diff not yet applied and the base answering, or the base's first pass not ended, is a lag).
/// The first answer may already be exact: the query-time gate seeds the tree and waits for it.
#[test]
fn an_answer_over_a_pending_tree_diff_is_incomplete() {
    saman::entry(|b2| {
        let root = Root::new(b2);
        let (_proj, wt) = project_with_tree(b2, &root);
        let (hub, mut c) = ready(b2, &root, 1);
        let first = query(&mut c, 1, &wt, json!({"mode": "text"}));
        let view = &first["result"]["view"];
        // complete exactly when nothing lags: the gate may have seeded the tree and built the base before it answered
        assert_eq!(
            first["result"]["complete"],
            view["lags"].is_null(),
            "{first}"
        );
        assert!(first["result"]["epoch"].is_u64(), "{first}");
        let a = seeded_answer(&mut c, &wt);
        let b = query(&mut c, 2, &wt, json!({"mode": "text"}));
        assert_eq!(b["result"]["complete"], true, "{a}\n{b}");
        assert_eq!(
            b["result"]["exact"][0]["path"], "core/branch.el",
            "the tree's own file: {b}"
        );
        assert!(
            b["result"]["epoch"].as_u64() >= first["result"]["epoch"].as_u64(),
            "{b}"
        );
        hub.end(b2);
    })
    .unwrap();
}

/// Pattern C (h6 T5). `search/usages` pages by a cursor of the epoch it was read at: each page goes on where the last
/// ended, and a cursor of an older epoch (the store moved) is refused rather than answered from other rows.
#[test]
fn usages_page_by_an_epoch_cursor() {
    saman::entry(|b| {
        let root = Root::new(b);
        let dir = root.dir.path().join("h/proj");
        let mut files = topic_files();
        for f in ["a", "b", "c"] {
            files.push((
                format!("use/{f}.el"),
                format!(";;; {f}.el\n\n(defun use-{f} ()\n  (drgnx-hub-call 1))\n"),
            ));
        }
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        repo(b, &dir, &refs);
        let (hub, mut c) = ready(b, &root, 1);
        let page = |c: &mut Client, id: u64, cursor: Option<&str>| {
            let mut p = json!({"root": dir, "name": "drgnx-hub-call", "limit": 1});
            if let Some(cur) = cursor {
                p["cursor"] = json!(cur);
            }
            call(c, id, "search/usages", p)
        };
        // rows are there before the first pass of the base ends, and the end of the pass moves the index: a cursor of
        // a page from before is refused
        base_built(&mut c, &dir, "drgnx-hub-call");
        let one = page(&mut c, 1, None);
        let cur = one["result"]["next"].as_str().unwrap().to_string();
        let two = page(&mut c, 100, Some(&cur));
        let (p1, p2) = (
            &one["result"]["usages"][0]["path"],
            &two["result"]["usages"][0]["path"],
        );
        assert!(p1.is_string() && p2.is_string() && p1 != p2, "{one}\n{two}");
        // the store moves on: a cursor of the old epoch is refused
        eitri::fs::write(b, dir.join("use/d.el"), "(drgnx-hub-call 2)\n").unwrap();
        git(b, &dir, &["add", "-A"]);
        git(b, &dir, &["commit", "-q", "-m", "two"]);
        // the watch refreshes the base: the new file is in a later snapshot
        let mut id = 100;
        skuld::wait_until("the commit is indexed", FAILED_AFTER.as_secs(), || {
            id += 1;
            let a = call(
                &mut c,
                id,
                "search/query",
                json!({"root": dir, "text": "drgnx-hub-call", "mode": "text"}),
            );
            a["result"]["exact"]
                .as_array()
                .is_some_and(|x| x.iter().any(|h| h["path"] == "use/d.el"))
                .then_some(())
        });
        let old = page(&mut c, id + 1, Some(&cur));
        assert_eq!(old["error"]["code"], "invalid-params", "{old}");
        assert_eq!(old["error"]["path"], "cursor", "{old}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C (h6b, one-engine design §3a rule 2). `include_ignored` brings in the files git ignores, but never one the
/// hub's deny-list refuses: neither `search/query` nor the MCP `search` tool answers from it.
#[test]
fn an_ignored_file_on_the_deny_list_never_answers() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let dir = root.dir.path().join("h/proj");
            repo(
                b,
                &dir,
                &[
                    (".gitignore", "build/\n"),
                    ("core/a.el", ";;; a.el\n(defun a () 1)\n"),
                ],
            );
            eitri::fs::create_dir_all_async(dir.join("build"))
                .await
                .unwrap();
            eitri::fs::write_async(dir.join("build/ok.txt"), "zebrafinch kept\n")
                .await
                .unwrap();
            let denied = dir.join("build/notes.txt");
            eitri::fs::write_async(&denied, "zebrafinch private\n")
                .await
                .unwrap();
            // the hidden files that the hub writes beside a mirror have the text of their file
            for hidden in [".notes.txt.mirror-swap", ".notes.txt.mirror-save-1"] {
                eitri::fs::write_async(dir.join("build").join(hidden), "zebrafinch private\n")
                    .await
                    .unwrap();
            }
            eitri::fs::write_async(
                root.dir.path().join("h/c/personal-notes-deny.json"),
                json!({"version": 1, "entries": [{"kind": "file", "path": denied}]}).to_string(),
            )
            .await
            .unwrap();
            let (hub, mut c) = ready(b, &root, 1);
            let a = call(
                &mut c,
                1,
                "search/query",
                json!({"root": dir, "text": "zebrafinch", "mode": "text", "include_ignored": true}),
            );
            let paths: Vec<&str> = a["result"]["exact"]
                .as_array()
                .unwrap_or_else(|| panic!("{a}"))
                .iter()
                .map(|h| h["path"].as_str().unwrap())
                .collect();
            assert_eq!(paths, ["build/ok.txt"], "{a}");
            let (_sid, sock) = session(&mut c, 2, &dir);
            let client = mcp!(&sock.with_file_name("search.sock"));
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "zebrafinch", "mode": "text", "include_ignored": true})
            );
            assert!(!failed, "{text}");
            assert!(text.contains("build/ok.txt\n1:"), "{text}");
            assert!(
                !text.contains("notes.txt") && !text.contains("private"),
                "{text}"
            );
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C. An empty answer says when files were left out, never of a private one, and a normal answer costs what it
/// did; a question about one file is ranked over that file, whatever the rest of the project holds.
#[test]
fn a_search_says_what_it_left_out_and_ranks_inside_a_path() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let dir = root.dir.path().join("h/proj");
            let strong: Vec<(String, String)> = (0..130)
                .map(|i| {
                    let text = format!(
                        "(defun noise-{i} ()\n  \"Wait longer each time before trying again.\"\n  {i})\n"
                    );
                    (format!("noise/n{i}.el"), text)
                })
                .collect();
            let mut files: Vec<(&str, &str)> = vec![
                (".gitignore", "build/\n"),
                (".env", "KEY=wgpu-hal\n"),
                ("private.lock", "wgpu-hal\n"),
                (
                    "core/engine_hold.el",
                    "(defun hold-wait (n)\n  \"The pause grows with each try.\"\n  n)\n",
                ),
            ];
            files.extend(strong.iter().map(|(p, t)| (p.as_str(), t.as_str())));
            repo(b, &dir, &files);
            eitri::fs::create_dir_all_async(dir.join("build"))
                .await
                .unwrap();
            eitri::fs::write_async(dir.join("build/out.txt"), "wgpu-hal\n")
                .await
                .unwrap();
            eitri::fs::write_async(
                root.dir.path().join("h/c/personal-notes-deny.json"),
                json!({"version": 1, "entries": [{"kind": "file", "path": dir.join("private.lock")}]})
                    .to_string(),
            )
            .await
            .unwrap();
            let (hub, mut c) = ready(b, &root, 1);
            base_built(&mut c, &dir, "hold-wait");
            let (_sid, sock) = session(&mut c, 1, &dir);
            let client = mcp!(&sock.with_file_name("search.sock"));
            let exact = |word: &str| json!({"query": word, "mode": "text"});
            let at = |word: &str, path: &str| json!({"query": word, "mode": "text", "path": path});
            const RULES: &str = "not searched: files that rules leave out (`why` on a path names the rule)\n";
            const IGNORED: &str =
                "not searched: dot paths and gitignored files (`include_ignored: true` searches them)\n";

            const NO_FILE: &str = "no file of the index matches the path: nothing was searched\n";

            // only private files hold the word: the answer says nothing of them
            for (ask, want) in [
                (exact("wgpu-hal"), "no results\n"),
                (at("wgpu-hal", "private.lock"), NO_FILE),
                (at("wgpu-hal", ".env"), NO_FILE),
            ] {
                let (failed, got) = tool!(client, "search", ask.clone());
                assert!(!failed, "{got}");
                assert_eq!(got, want, "{ask}");
            }
            let (_, hit_before) = tool!(client, "search", exact("hold-wait"));

            eitri::fs::write_async(dir.join("Cargo.lock"), "name = \"wgpu-hal\"\n")
                .await
                .unwrap();
            // the pass for this write has ended: the hub answers with no lag, which before that it cannot (its gate
            // proves that the watcher told of every write before the question)
            base_built(&mut c, &dir, "hold-wait");
            for (ask, first) in [
                (exact("wgpu-hal"), "no results\n"),
                (at("wgpu-hal", "Cargo.lock"), NO_FILE),
            ] {
                let (failed, got) = tool!(client, "search", ask.clone());
                assert!(!failed, "{got}");
                assert_eq!(got, format!("{first}{RULES}"), "{ask}");
            }
            for path in ["build/out.txt", "build"] {
                let (_, got) = tool!(client, "search", at("wgpu-hal", path));
                assert_eq!(got, format!("{NO_FILE}{IGNORED}"), "{path}");
            }
            // braces are alternatives, with `**` and without; one that does not exist takes nothing from the others
            for path in ["{core,noise}/**", "{core,nothing,noise}/**", "{core,nothing}"] {
                let (failed, got) = tool!(client, "search", at("hold-wait", path));
                assert!(!failed, "{got}");
                assert!(got.contains("(defun hold-wait"), "{path}: {got}");
                // the one that matches no file is named, under what the others answered
                let named = got.contains("no file of the index matches `nothing");
                assert_eq!(named, path.contains("nothing"), "{path}: {got}");
                // one that matches is never named, not as a name and not as a folder
                assert!(!got.contains("`core") && !got.contains("`noise"), "{path}: {got}");
            }
            for tool in ["symbols", "find_usages"] {
                let ask = json!({"name": "hold-wait", "path": "{core,nothing}/**"});
                let (failed, got) = tool!(client, tool, ask);
                assert!(!failed, "{tool}: {got}");
                let line = "no file of the index matches `nothing/**`: not searched";
                assert!(got.contains(line), "{tool}: {got}");
            }
            // `commits` takes one file: a path that no commit touched is refused, never "no commits"
            let mut id = 900;
            skuld::wait_until("the history is read", FAILED_AFTER.as_secs(), || {
                id += 1;
                let ask = json!({"root": dir, "path": "core/engine_hold.el"});
                let a = call(&mut c, id, "search/commits", ask);
                let commits = a["result"]["commits"].as_array();
                commits.is_some_and(|c| !c.is_empty()).then_some(())
            });
            let (failed, got) = tool!(client, "commits", json!({"path": "{core,noise}"}));
            assert!(failed, "{got}");
            assert!(got.contains("no commit of the history touched"), "{got}");
            // a path that matches no file is said, never "no results"
            let (failed, got) = tool!(client, "search", at("hold-wait", "{nothing,other}/**"));
            assert!(!failed, "{got}");
            assert_eq!(got, NO_FILE);
            for tool in ["symbols", "find_usages"] {
                let ask = json!({"name": "hold-wait", "path": "{nothing,other}/**"});
                let (failed, got) = tool!(client, tool, ask);
                assert!(failed, "{tool}: {got}");
                assert!(got.contains("no file of the index matches"), "{tool}: {got}");
            }
            // a normal answer costs no more than before
            let (_, hit_after) = tool!(client, "search", exact("hold-wait"));
            assert_eq!(hit_after, hit_before);
            assert!(!hit_after.contains("not searched"), "{hit_after}");

            // the one file of the path is ranked, though 130 files hold the question's words better
            let (failed, got) = tool!(
                client,
                "search",
                json!({"query": "wait longer each time before trying again", "path": "core/engine_hold.el"})
            );
            assert!(!failed, "{got}");
            assert!(got.starts_with("core/engine_hold.el:"), "{got}");
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}

/// Pattern C (h6 T5). The MCP `search` tool takes the modes too: `text` lists the exact hits as `path:line: text`, in
/// path and line order, before anything ranked.
#[test]
fn the_mcp_search_tool_takes_a_mode() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let root = Root::new(b);
            settings(b, &root, "agents.mcp = [\"coordination\", \"search\"]");
            let proj = project(b, &root, "proj");
            let (hub, mut c) = ready(b, &root, 1);
            base_built(&mut c, &proj, "drgnx-hub-call");
            let (_sid, sock) = session(&mut c, 1, &proj);
            let client = mcp!(&sock.with_file_name("search.sock"));
            let (failed, text) = tool!(
                client,
                "search",
                json!({"query": "drgnx-hub-call", "mode": "text"})
            );
            assert!(!failed, "{text}");
            let lines: Vec<&str> = text.lines().take(3).collect();
            assert_eq!(
                lines,
                [
                    "core/hub.el",
                    "1:;;; core/hub.el --- drgnx-hub-call",
                    "3:(defun drgnx-hub-call (arg)"
                ],
                "{text}"
            );
            client.cancel().await.unwrap();
            hub.end(b);
        })
    })
    .unwrap()
}
