//! The whole way of an agent's call that asks a language server: the tool at the hub, the user's settings and the trust of
//! a made-up project, the port of the language servers, the server's service, the proof of the change and the write into
//! the overlay. Only the start of the server's program is replaced: a `test-hooks` hub takes its answers from the file
//! that `DRGNX_TEST_LSP_STAND_IN` names.
#![cfg(feature = "test-hooks")]

use crate::control::{Bridge, tool_text};
use crate::support::{Client, FAILED_AFTER, Hub, Root};
use serde_json::{Value, json};
use std::path::Path;

const A: &str = "def area(r):\n    return r\n";
const B: &str = "import os\nfrom a import area\nx = area(1)\n";

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// The range from (LINE, FROM) to (LINE_TO, TO), as a server writes it.
fn range(line: u32, from: u32, line_to: u32, to: u32) -> Value {
    json!({"start": {"line": line, "character": from}, "end": {"line": line_to, "character": to}})
}

/// What the stand-in answers for the project PROJ: the places of the name in `a.py` and `b.py`, which the two names of
/// this test fill alike.
fn answers(proj: &Path) -> Value {
    let uri = |file: &str| format!("file://{}", proj.join(file).display());
    let (a, b) = (uri("a.py"), uri("b.py"));
    let edit = |line, from| json!({"range": range(line, from, line, from + 4), "newText": "size"});
    let renamed =
        json!({"changes": {(a.as_str()): [edit(0, 4)], (b.as_str()): [edit(1, 14), edit(2, 4)]}});
    let places = json!([
        {"uri": a, "range": range(0, 4, 0, 8)},
        {"uri": b, "range": range(1, 14, 1, 18)},
        {"uri": b, "range": range(2, 4, 2, 8)},
    ]);
    let unused = json!([{
        "title": "Remove unused imports",
        "kind": "source.removeUnusedImports",
        "edit": {"changes": {(b.as_str()): [{"range": range(0, 0, 1, 0), "newText": ""}]}},
    }]);
    json!({
        "textDocument/prepareRename": range(0, 4, 0, 8),
        "textDocument/rename": renamed,
        "textDocument/references": places,
        "textDocument/codeAction b.py": unused,
        "textDocument/hover": {"contents": {"kind": "plaintext", "value": "(r, k) -> int"}},
    })
}

fn call(c: &mut Client, id: u64, method: &str, params: Value) {
    c.send(json!({"id": id, "method": method, "params": params}));
    let answer = c.answer(id).0;
    assert!(answer["error"].is_null(), "{method}: {answer}");
}

struct Agent {
    bridge: Bridge,
    id: u64,
}

impl Agent {
    /// The answer of TOOL, a refusal too.
    fn told(&mut self, b: &saman::Blocking, tool: &str, args: Value) -> String {
        self.id += 1;
        self.bridge.send(
            json!({"jsonrpc": "2.0", "id": self.id, "method": "tools/call",
            "params": {"name": tool, "arguments": args.clone()}}),
        );
        let answer = self
            .bridge
            .answer(b, self.id, FAILED_AFTER)
            .unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        match answer["error"]["message"].as_str() {
            Some(why) => why.to_owned(),
            None => tool_text(&answer),
        }
    }

    /// The handle of line 1 of `a.py`, which holds TEXT, as a search shows it.
    fn def(&mut self, b: &saman::Blocking, text: &str) -> String {
        let lines = self.told(
            b,
            "code",
            json!({"op": "search", "args": {"query": text, "mode": "text", "handles": true}}),
        );
        let at = lines
            .find("a.py:1@")
            .unwrap_or_else(|| panic!("{text}: {lines}"));
        let shown = lines[at..].split(char::is_whitespace).next();
        shown.unwrap_or_default().trim_end_matches(':').to_owned()
    }

    /// The two files as the session has them.
    fn files(&mut self, b: &saman::Blocking) -> String {
        self.told(
            b,
            "code",
            json!({"op": "read", "args": {"paths": ["a.py", "b.py"], "full": true}}),
        )
    }
}

#[test]
fn an_agent_changes_and_asks_through_the_language_server_of_an_allowed_project() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let proj = root.dir.path().join("h/p");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        git(b, &proj, &["init", "-q"]);
        git(b, &proj, &["config", "user.name", "t"]);
        git(b, &proj, &["config", "user.email", "t@example.invalid"]);
        eitri::fs::write(b, proj.join("a.py"), A).unwrap();
        eitri::fs::write(b, proj.join("b.py"), B).unwrap();
        git(b, &proj, &["add", "-A"]);
        git(b, &proj, &["commit", "-q", "-m", "one"]);
        let file = root.dir.path().join("answers.json");
        eitri::fs::write(b, &file, answers(&proj).to_string()).unwrap();
        root.extra
            .push(("DRGNX_TEST_LSP_STAND_IN".into(), file.display().to_string()));

        let mut hub = Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        call(
            &mut c,
            1,
            "outside/bind",
            json!({"kind": "test", "root": proj, "role": "worker"}),
        );
        let each = json!({"pyright": {"command": ["/bin/server"]}});
        for (id, key, value) in [(2, "servers.here", json!(true)), (3, "servers.each", each)] {
            let params = json!({"key": key, "value": value, "level": "user"});
            call(&mut c, id, "settings/set", params);
        }
        // a search before the first pass has ended says that it cannot know
        crate::search_query::base_built(&mut c, &proj, "area");
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let mut agent = Agent { bridge, id: 100 };
        let signature = |def: &str| {
            json!({"op": "signature", "args": {
                "def": def, "edits": [{"add": {"at": 1, "decl": "k", "value": "2"}}]}})
        };

        // the project does not allow the server yet: its folder is not trusted
        let def = agent.def(b, "def area");
        let refused = agent.told(b, "change", signature(&def));
        assert!(refused.contains("the folder is not trusted"), "{refused}");
        let files = agent.files(b);
        assert!(files.contains("def area(r):"), "{files}");
        call(
            &mut c,
            4,
            "agents/trust-folder",
            json!({"path": proj, "trusted": true}),
        );

        let renamed = agent.told(
            b,
            "change",
            json!({"op": "rename", "args": {"def": def, "to": "size"}}),
        );
        assert!(renamed.contains("language server pyright"), "{renamed}");
        let files = agent.files(b);
        assert!(files.contains("from a import size\nx = size(1)"), "{files}");

        let def = agent.def(b, "def size");
        let signed = agent.told(b, "change", signature(&def));
        let files = agent.files(b);
        assert!(files.contains("def size(r, k):"), "{signed}\n{files}");
        assert!(files.contains("x = size(1, 2)"), "{signed}\n{files}");

        let pruned = agent.told(
            b,
            "change",
            json!({"op": "imports", "args": {"prune": true}}),
        );
        assert!(pruned.contains("language server pyright"), "{pruned}");
        let files = agent.files(b);
        assert!(!files.contains("import os"), "{pruned}\n{files}");

        let typed = agent.told(
            b,
            "code",
            json!({"op": "type", "args": {"path": "a.py", "line": 1, "name": "size"}}),
        );
        assert!(typed.contains("(r, k) -> int"), "{typed}");

        // all of it is in the overlay: the disk is as it was
        for (path, text) in [("a.py", A), ("b.py", B)] {
            let disk = eitri::read_string(b, &proj.join(path), 1 << 20).unwrap();
            assert_eq!(disk, text, "{path}");
        }
        hub.end(b);
    })
    .unwrap();
}
