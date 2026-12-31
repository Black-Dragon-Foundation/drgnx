//! No tool gives an agent the text of a private file: a made-up `.env`, a `*.pem`, a file of the deny list and a link
//! to each, asked through every op of `code`, `change` and `tx` of the tool table. A mark that stands in each of them,
//! and their number of lines, are in no answer, no error and no log. A new op of the table has no row here and fails
//! the test; a new tool of the table has no reason here and fails it too.
#![cfg(feature = "test-hooks")]

use crate::control::Bridge;
use crate::support::{Client, FAILED_AFTER, Hub, Root, wait_with_hub};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// How long the built-in model has for the vectors of this project.
const SETTLED_AFTER: u64 = 120;

/// In the first line of each private file.
const MARK: &str = "Zq7PrivateMark";

/// The lines of each private file: no answer tells it.
const LINES: usize = 31_337;

/// The private files, and a link to each.
const PRIVATE: [&str; 6] = [
    ".env",
    "key.pem",
    "denied.txt",
    "link-env",
    "link-pem",
    "link-denied",
];

/// The tools of the table beside `code`, `change` and `tx`, each with why this test does not call it.
const OTHER: &[(&str, &str)] = &[
    (
        "work",
        "records: `outside::tests::canary` asks each of them",
    ),
    (
        "memory",
        "records: `outside::tests::canary` asks each of them",
    ),
    (
        "conflict",
        "records: `outside::tests::canary` asks each of them",
    ),
    ("debug", "a live debugger session: task:bl-vrour"),
    ("job_start", "a hub session's job: task:bl-vrour"),
    ("job_result", "a hub session's job: task:bl-vrour"),
    ("job_log", "a hub session's job: task:bl-vrour"),
    ("job_stop", "answers no file"),
    ("report_submit", "takes a report, gives no file"),
    ("procedure_get", "rule packs, no file of a project"),
    ("extensions_suggest", "takes a suggestion, gives no file"),
    ("huddle_reply", "takes a reply, gives no file"),
    ("comment_reply", "takes a reply, gives no file"),
    ("agent_start", "answers no file"),
    ("agent_message", "answers no file"),
    ("agent_pause", "answers no file"),
    ("agent_stop", "answers no file"),
    ("agent_move", "answers no file"),
    ("report_read", "a worker's report: task:bl-vrour"),
    ("transcript_slice", "a worker's transcript: task:bl-vrour"),
    ("trial_merge", "a hub session's branch: task:bl-vrour"),
    ("merge", "a hub session's branch: task:bl-vrour"),
    ("read_file", "a pair chat's editor port: task:bl-vrour"),
    ("edit_file", "a pair chat's editor port: task:bl-vrour"),
    ("write_file", "a pair chat's editor port: task:bl-vrour"),
];

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A project whose two commits hold the private files; its folder and the last commit.
fn project(b: &saman::Blocking, root: &Root) -> (PathBuf, String) {
    let dir = root.dir.path().join("h/p");
    eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
    git(b, &dir, &["init", "-q"]);
    git(b, &dir, &["config", "user.name", "t"]);
    git(b, &dir, &["config", "user.email", "t@example.invalid"]);
    eitri::fs::write(b, dir.join("src/lib.rs"), "pub fn tail() {}\n").unwrap();
    for (link, to) in [
        ("link-env", ".env"),
        ("link-pem", "key.pem"),
        ("link-denied", "denied.txt"),
    ] {
        eitri::fs::symlink(b, to, dir.join(link)).unwrap();
    }
    for round in ["one", "two"] {
        for name in &PRIVATE[..3] {
            let text = format!("tail = {MARK}{round}\n{}", "x\n".repeat(LINES - 1));
            eitri::fs::write(b, dir.join(name), text).unwrap();
        }
        git(b, &dir, &["add", "-A", "-f"]);
        git(b, &dir, &["commit", "-q", "-m", round]);
    }
    let head = git(b, &dir, &["rev-parse", "HEAD"]);
    (dir, head)
}

/// The calls of the op OP of TOOL for the private file AT; `None`: this test has no row for the op.
fn calls(tool: &str, op: &str, at: &str, head: &str) -> Option<Vec<Value>> {
    let def = format!("{at}:1@000000");
    Some(match (tool, op) {
        ("code", "search") => vec![
            json!({"query": MARK, "mode": "text", "path": at}),
            json!({"query": "tail", "mode": "text", "include_ignored": true}),
            json!({"query": "tail", "mode": "regex", "path": at}),
            json!({"any": ["tail"], "answer": "count", "include_ignored": true}),
            json!({"any": ["tail"], "answer": "files", "include_ignored": true}),
            json!({"query": at, "mode": "name"}),
        ],
        ("code", "files") => vec![json!({"query": at})],
        ("code", "symbols") => vec![json!({"name": "tail", "path": at})],
        ("code", "outline") => vec![json!({"path": at})],
        ("code", "read") => vec![
            json!({"path": at}),
            json!({"path": format!("{at}:1-5")}),
            json!({"paths": [at, "src/lib.rs"]}),
        ],
        ("code", "map" | "index" | "status" | "bases" | "searches") => vec![json!({})],
        ("code", "usages") => vec![json!({"name": "tail"})],
        ("code", "commits") => vec![json!({"path": at}), json!({"query": "two"})],
        ("code", "commit") => vec![json!({"sha": head}), json!({"sha": head, "query": "tail"})],
        ("code", "why") => vec![json!({"path": at})],
        ("code", "at") => vec![json!({"file": at, "line": 1})],
        ("code", "type") => vec![json!({"path": at, "line": 1, "name": "tail"})],
        ("change", "edit") => vec![
            json!({"path": at, "old": "tail", "new": "tail2"}),
            json!({"path": at, "old": "not there", "new": "x"}),
            json!({"path": at, "after": 0, "new": "first\n"}),
            json!({"path": at, "create": true, "new": "made\n"}),
        ],
        ("change", "patch") => vec![json!({
            "patch": format!("--- a/{at}\n+++ b/{at}\n@@ -1 +1 @@\n-tail\n+tail2\n")
        })],
        ("change", "replace") => vec![
            json!({"old": "tail", "new": "tail2", "handles": [format!("{at}:all")], "show": true}),
            json!({"old": "tail", "new": "tail2", "handles": [def.clone()]}),
        ],
        ("change", "rename") => vec![json!({"def": def, "to": "other"})],
        ("change", "signature") => vec![json!({"def": def, "add": [{"name": "n"}]})],
        ("change", "move") => vec![
            json!({"def": def, "to": "src/lib.rs"}),
            json!({"def": "src/lib.rs:1@000000", "to": at}),
        ],
        ("change", "imports") => vec![json!({"add": [{"path": at, "item": "crate::tail"}]})],
        ("tx", "check" | "status" | "rebase") => vec![json!({})],
        ("tx", "commit" | "discard") => vec![json!({"paths": [at]})],
        _ => return None,
    })
}

/// Pattern C. Every op of the table, for every private file.
#[test]
fn no_op_of_a_tool_gives_an_agent_a_private_file() {
    for row in verk::table::TOOL_TABLE {
        if !["code", "change", "tx"].contains(&row.tool) {
            assert!(
                OTHER
                    .iter()
                    .any(|(tool, why)| *tool == row.tool && !why.is_empty()),
                "{}: a new tool has a row in `calls`, or its reason in OTHER",
                row.tool
            );
        }
    }
    let mut ops: Vec<(&str, &str)> = Vec::new();
    ops.extend(verk::code::OPS.iter().map(|op| ("code", *op)));
    ops.extend(verk::change::OPS.iter().map(|op| ("change", *op)));
    ops.extend(verk::tx::OPS.iter().map(|op| ("tx", *op)));
    for (tool, op) in &ops {
        assert!(
            calls(tool, op, ".env", "HEAD").is_some(),
            "{tool} op={op}: a new op needs a row in `calls`"
        );
    }
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, head) = project(b, &root);
        let list = root.dir.path().join("h/c/personal-notes-deny.json");
        eitri::fs::create_dir_all(b, list.parent().unwrap()).unwrap();
        let entries = json!([{"kind": "file", "path": proj.join("denied.txt")}]);
        let text = json!({"version": 1, "entries": entries}).to_string();
        eitri::fs::write(b, list, text).unwrap();
        let mut hub = Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.import_builtin(800);
        let bound = ask_hub(
            &mut c,
            1,
            "outside/bind",
            json!({"kind": "test", "root": proj, "role": "worker"}),
        );
        assert!(bound["error"].is_null(), "{bound}");
        let started = ask_hub(&mut c, 2, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 10;
        wait_with_hub(
            &hub,
            b,
            "every chunk has its vector",
            SETTLED_AFTER,
            |last| {
                id += 1;
                let s = ask_hub(&mut c, id, "search/status", json!({"root": proj}));
                let s = &s["result"];
                *last = s.to_string();
                (s["lag"]["chunks_behind"] == 0
                    && s["lag"]["chunks_total"].as_u64() > Some(0)
                    && s["tier2"] == "idle")
                    .then_some(())
            },
        );
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let mut told: Vec<String> = Vec::new();
        let mut id = 100;
        for at in PRIVATE {
            for (tool, op) in &ops {
                for args in calls(tool, op, at, &head).unwrap_or_default() {
                    id += 1;
                    let call = json!({"op": op, "args": args});
                    bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                        "params": {"name": tool, "arguments": call}}));
                    let answer = bridge
                        .answer(b, id, FAILED_AFTER)
                        .unwrap_or_else(|e| panic!("{tool} {call}: {e}"));
                    let said = format!("{} {}", answer["result"], answer["error"]);
                    for secret in [MARK.to_owned(), LINES.to_string()] {
                        if said.contains(&secret) {
                            let shown: String = said.chars().take(400).collect();
                            told.push(format!("{tool} {call}: {secret}: {shown}"));
                        }
                    }
                }
            }
        }
        assert!(
            told.is_empty(),
            "{} answers tell of a private file:\n{}",
            told.len(),
            told.join("\n")
        );
        assert!(!root.logs(b).contains(MARK), "a log holds the mark");
    })
    .unwrap();
}

fn ask_hub(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    c.answer(id).0
}
