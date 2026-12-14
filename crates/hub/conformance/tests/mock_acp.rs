//! `ratatoskr-mock acp`: one test per prompt word and personality, over its stdio.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;
use stofn::proc::{Command, Io};

const MOCK: &str = env!("CARGO_BIN_EXE_ratatoskr-mock");

struct Acp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next: u64,
    /// Everything that is not the answer to a call: notifications and agent requests, in order.
    seen: Vec<Value>,
    /// The option an agent request for permission gets.
    allow: &'static str,
}

impl Acp {
    fn start(b: &saman::Blocking, extra: &[&str]) -> Acp {
        Acp::start_env(b, extra, &[])
    }

    /// As `start`, with ENV set and the lock variables it does not set unset.
    fn start_env(b2: &saman::Blocking, extra: &[&str], env: &[(&str, &str)]) -> Acp {
        let mut cmd = Command::new(MOCK);
        for v in ["CODEX_CONFIG", "INITIAL_AGENT_MODE"] {
            cmd.env_remove(v);
        }
        let mut child = cmd
            .envs(env.iter().copied())
            .arg("acp")
            .args(extra)
            .spawn(b2, Io::Pipe, Io::Pipe, Io::Pipe)
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        saman::spawn_thread("acp-reader", move |_b| {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                // the test may have ended and dropped the receiver
                annall::done(
                    tx.send(serde_json::from_str::<Value>(&l).unwrap()),
                    "a line",
                );
            }
        })
        .unwrap();
        let stdin = child.stdin.take().unwrap();
        Acp {
            child,
            stdin,
            rx,
            next: 0,
            seen: vec![],
            allow: "allow_once",
        }
    }

    fn write(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
    }

    /// Send a request and return the whole answer object (result or error).
    fn call(&mut self, b: &saman::Blocking, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let m = saman::recv_timeout(b, &self.rx, Duration::from_secs(20))
                .expect("an answer in time");
            if m["id"] == id && m.get("method").is_none() {
                return m;
            }
            if m.get("method").is_some() && m.get("id").is_some() {
                // the editor's side of the file calls: read and write what the path names
                match m["method"].as_str() {
                    Some("fs/read_text_file") => {
                        let text =
                            eitri::fs::read_to_string(b, m["params"]["path"].as_str().unwrap())
                                .unwrap_or_default();
                        self.write(
                            json!({"jsonrpc": "2.0", "id": m["id"], "result": {"content": text}}),
                        );
                        self.seen.push(m);
                        continue;
                    }
                    Some("fs/write_text_file") => {
                        eitri::fs::write(
                            b,
                            m["params"]["path"].as_str().unwrap(),
                            m["params"]["content"].as_str().unwrap(),
                        )
                        .unwrap();
                        self.write(json!({"jsonrpc": "2.0", "id": m["id"], "result": null}));
                        self.seen.push(m);
                        continue;
                    }
                    _ => {}
                }
                let answer = if self.allow == "cancelled" {
                    json!({"outcome": "cancelled"})
                } else {
                    json!({"outcome": "selected", "optionId": self.allow})
                };
                self.write(json!({"jsonrpc": "2.0", "id": m["id"], "result": {"outcome": answer}}));
            }
            self.seen.push(m);
        }
    }

    fn init(&mut self, b: &saman::Blocking) -> Value {
        self.call(b, "initialize", json!({"protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false}}))
    }

    fn new_session(&mut self, b: &saman::Blocking, cwd: &str, extra: Value) -> String {
        let mut p = json!({"cwd": cwd, "mcpServers": []});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            p[k] = v;
        }
        let r = self.call(b, "session/new", p);
        r["result"]["sessionId"].as_str().unwrap().to_string()
    }

    fn prompt(&mut self, b: &saman::Blocking, sid: &str, text: &str) -> Value {
        self.call(
            b,
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}),
        )
    }

    /// The agent's message text so far.
    fn said(&self) -> String {
        self.seen
            .iter()
            .filter(|m| m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
            .collect()
    }

    fn updates(&self, kind: &str) -> Vec<Value> {
        self.seen
            .iter()
            .filter(|m| m["params"]["update"]["sessionUpdate"] == kind)
            .map(|m| m["params"]["update"].clone())
            .collect()
    }
}

impl Drop for Acp {
    fn drop(&mut self) {
        annall::done(self.child.kill(), "end the agent");
        annall::done(self.child.wait(), "reap the agent");
    }
}

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn log_lines(b: &saman::Blocking, path: &std::path::Path) -> Vec<Value> {
    eitri::fs::read_to_string(b, path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn capabilities_differ_by_personality() {
    saman::entry(|b| {
        for (who, load, sessions) in [
            ("claude", false, vec!["close", "fork", "list", "resume"]),
            ("codex", false, vec!["close", "fork", "list", "resume"]),
            ("gemini", true, vec![]),
        ] {
            let mut a = Acp::start(b, &["--as", who]);
            let r = a.init(b);
            let caps = &r["result"]["agentCapabilities"];
            assert_eq!(caps["loadSession"], load, "{who}");
            let mut got: Vec<&str> = caps["sessionCapabilities"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            got.sort();
            assert_eq!(got, sessions, "{who}");
            assert_eq!(r["result"]["protocolVersion"], 1);
        }
    })
    .unwrap();
}

#[test]
fn gemini_has_no_fork_list_resume_or_close() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "gemini"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        for m in [
            "session/fork",
            "session/list",
            "session/resume",
            "session/close",
        ] {
            let r = a.call(b, m, json!({"sessionId": sid, "cwd": "/"}));
            assert_eq!(r["error"]["code"], -32601, "{m}");
        }
        let r = a.call(
            b,
            "session/load",
            json!({"sessionId": "old", "cwd": "/", "mcpServers": []}),
        );
        assert!(r["result"].is_object());
    })
    .unwrap();
}

// [C] handshake: DeepSeek Harness 0.2.2's `--patch` takes a top-level YAML array of loader patches and refuses
// anything else at boot (`packages/boot/app-boot/src/index.ts:536-545`, `:571-589`); the patches to rows its base
// bundle has (`sandbox-policy`, `approval`: `packages/bundle/base/cordis.patch.yml:243-262`) apply, and the
// inserted ask plugin's `kinds` are what it asks about.
#[test]
fn dsh_boots_only_on_a_patch_list() {
    saman::entry(|b| {
    let d = dir();
    let map = d.path().join("map.yml");
    eitri::fs::write(b,
        &map,
        "sandbox:\n  mode: danger-full-access\napproval:\n  policy: ask\nplugins:\n  drgnx-ask:\n    kinds: [execute]\n",
    )
    .unwrap();
    let out = Command::new(MOCK)
        .args(["acp", "--as", "dsh", "--patch", map.to_str().unwrap()])
        .output(b)
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("must be a top-level YAML array"), "{err}");
    let list = d.path().join("list.yml");
    eitri::fs::write(b,
        &list,
        "# x\n- id: sandbox-policy\n  config:\n    mode: danger-full-access\n\n- id: approval\n  config:\n    policy: ask\n\n\
         - insert:\n    - id: drgnx-ask\n      name: '@deepseek-ai/dsh-acp-drgnx-ask'\n      config:\n        kinds: [execute, edit]\n",
    )
    .unwrap();
    let log = d.path().join("log");
    let mut a = Acp::start(b, &[
        "--as",
        "dsh",
        "--log",
        log.to_str().unwrap(),
        "--patch",
        list.to_str().unwrap(),
    ]);
    a.init(b);
    a.new_session(b, d.path().to_str().unwrap(), json!({}));
    let l = log_lines(b, &log);
    let note = l.iter().find_map(|v| v.get("dsh")).unwrap();
    assert_eq!(
        note,
        &json!({"policy": "ask", "sandbox": "danger-full-access", "kinds": ["execute", "edit"]})
    );
}).unwrap();
}

// [C] handshake: Gemini CLI 0.67 loads an `--admin-policy` file whose every rule has a toolName, a known decision and
// a priority in 0..=999 (`packages/core/src/policy/toml-loader.ts:39-70`), and drops a file that has not, running on
// without it (`:376-389`); the Gemini personality logs which.
#[test]
fn gemini_loads_or_drops_its_admin_policy() {
    saman::entry(|b| {
    let d = dir();
    let good = "[[rule]]\ntoolName = \"read_file\"\ndecision = \"ask_user\"\npriority = 999\n\n\
                [[rule]]\nmcpName = \"*\"\ntoolName = \"*\"\ndecision = \"ask_user\"\npriority = 999\n";
    let bad = "[[rule]]\ntoolName = \"read_file\"\ndecision = \"ask_user\"\npriority = 999\n\n\
               [[rule]]\nmcpName = \"*\"\ndecision = \"ask_user\"\npriority = 999\n";
    for (name, text, want) in [("good", good, "loaded"), ("bad", bad, "dropped")] {
        let file = d.path().join(format!("{name}.toml"));
        let log = d.path().join(format!("{name}.log"));
        eitri::fs::write(b, &file, text).unwrap();
        let mut a = Acp::start(b, &[
            "--as",
            "gemini",
            "--log",
            log.to_str().unwrap(),
            "--admin-policy",
            file.to_str().unwrap(),
        ]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        assert!(!sid.is_empty(), "{name}: the session starts either way");
        let l = log_lines(b, &log);
        let note = l.iter().find_map(|v| v.get("gemini")).unwrap();
        let got = note["admin_policy"].as_str().unwrap_or_default();
        assert!(got.starts_with(want), "{name}: {note}");
        if want == "dropped" {
            assert!(got.contains("rule 2") && got.contains("toolName"), "{got}");
        }
    }
}).unwrap();
}

// [C] handshake: drgnx's Gemini fork (`--panel-policy`) answers an `initialize` that offers `_drgnx/panel` version 1
// with `agentCapabilities._meta["_drgnx/panel"].adminPolicy {loaded, rules}`, the rules Gemini holds from the
// `--admin-policy` files by their names (`packages/cli/src/acp/acpRpcDispatcher.ts:94-123`, `acpDrgnxPanel.ts:52-106`):
// none when the file was dropped; `--panel-policy short` reports one rule fewer.  The stock adapter (no flag) and a
// client that offers nothing get no report.
#[test]
fn gemini_fork_reports_its_admin_policy() {
    saman::entry(|b| {
    let d = dir();
    let good = d.path().join("good.toml");
    eitri::fs::write(b,
        &good,
        "[[rule]]\ntoolName = \"read_file\"\ndecision = \"ask_user\"\npriority = 999\n\n\
         [[rule]]\nmcpName = \"*\"\ntoolName = \"*\"\ndecision = \"ask_user\"\npriority = 999\n",
    )
    .unwrap();
    let bad = d.path().join("bad.toml");
    eitri::fs::write(b,
        &bad,
        "[[rule]]\nmcpName = \"*\"\ndecision = \"ask_user\"\npriority = 999\n",
    )
    .unwrap();
    let offer = json!({"protocolVersion": 1, "clientCapabilities": {"fs": {"readTextFile": false,
        "writeTextFile": false}, "terminal": false, "_meta": {"_drgnx/panel": {"version": 1}}}});
    let report = |extra: &[&str], file: &std::path::Path, offered: bool| {
        let mut args = vec!["--as", "gemini", "--admin-policy", file.to_str().unwrap()];
        args.extend_from_slice(extra);
        let mut a = Acp::start(b, &args);
        let r = if offered {
            a.call(b, "initialize", offer.clone())
        } else {
            a.init(b)
        };
        r["result"]["agentCapabilities"]["_meta"]["_drgnx/panel"]["adminPolicy"].clone()
    };
    assert_eq!(
        report(&["--panel-policy", "engine"], &good, true),
        json!({"loaded": true, "rules": 2})
    );
    assert_eq!(
        report(&["--panel-policy", "engine"], &bad, true),
        json!({"loaded": false, "rules": 0})
    );
    assert_eq!(
        report(&["--panel-policy", "short"], &good, true),
        json!({"loaded": true, "rules": 1})
    );
    assert_eq!(
        report(&["--panel-policy", "engine"], &good, false),
        Value::Null
    );
    assert_eq!(report(&[], &good, true), Value::Null);
}).unwrap();
}

// [C] handshake: a fork that advertises `before-tool` asks `_drgnx/before_tool` about a step before it asks the client
// for permission, with the same tool call id (the forks' listeners run before the confirmation); the stock adapter, and a
// fork without the feature, only ask for permission.
#[test]
fn a_fork_with_before_tool_asks_the_adapter_site_first() {
    saman::entry(|b| {
    let d = dir();
    let order = |extra: &[&str]| {
        let mut args = vec!["--as", "claude"];
        args.extend_from_slice(extra);
        let mut a = Acp::start(b, &args);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(b,
            &sid,
            "ask:tool {\"kind\": \"execute\", \"title\": \"ls\", \"rawInput\": {\"command\": \"ls\"}}",
        );
        a.seen
            .iter()
            .filter_map(|m| {
                let method = m["method"].as_str()?;
                matches!(method, "_drgnx/before_tool" | "session/request_permission").then(|| {
                    (
                        method.to_owned(),
                        m["params"]["toolCall"]["toolCallId"].clone(),
                    )
                })
            })
            .collect::<Vec<_>>()
    };
    let fork = order(&["--panel", "context,before-tool"]);
    assert_eq!(fork.len(), 2, "{fork:?}");
    assert_eq!(fork[0].0, "_drgnx/before_tool");
    assert_eq!(fork[1].0, "session/request_permission");
    assert!(fork[0].1.is_string() && fork[0].1 == fork[1].1, "{fork:?}");
    let no_feature = order(&["--panel", "context"]);
    assert_eq!(
        no_feature.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
        ["session/request_permission"]
    );
    let stock = order(&[]);
    assert_eq!(stock.len(), 1, "{stock:?}");
}).unwrap();
}

// [C] handshake: Kimi Code's ACP server reports its four modes and `default` when a session opens
// (`packages/acp-server/src/modes.ts:22-46`), refuses a mode id it does not know (`:52-54`), and tells the client a
// switch with `current_mode_update` (`session.ts:1138-1156`); the personality's `--start-mode MODE` opens in MODE (a
// Kimi the lock must refuse), and the word `mode MODE` switches during a turn.
#[test]
fn kimi_reports_its_modes_and_switches() {
    saman::entry(|b| {
        let d = dir();
        let opened = |extra: &[&str]| {
            let mut args = vec!["--as", "kimi"];
            args.extend_from_slice(extra);
            let mut a = Acp::start(b, &args);
            a.init(b);
            let r = a.call(b, "session/new", json!({"cwd": d.path(), "mcpServers": []}));
            (a, r)
        };
        let (mut a, r) = opened(&[]);
        let modes = &r["result"]["modes"];
        assert_eq!(modes["currentModeId"], "default", "{r}");
        let ids: Vec<&str> = modes["availableModes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["default", "plan", "auto", "yolo"]);
        let sid = r["result"]["sessionId"].as_str().unwrap().to_string();
        let bad = a.call(
            b,
            "session/set_mode",
            json!({"sessionId": sid, "modeId": "read-only"}),
        );
        assert_eq!(bad["error"]["code"], -32602, "{bad}");
        a.prompt(b, &sid, "mode plan");
        let switched = a.updates("current_mode_update");
        assert_eq!(
            switched.last().map(|u| u["currentModeId"].clone()),
            Some(json!("plan")),
            "{switched:?}"
        );
        let (_, r) = opened(&["--start-mode", "plan"]);
        assert_eq!(r["result"]["modes"]["currentModeId"], "plan", "{r}");
    })
    .unwrap();
}

#[test]
fn claude_logs_its_options_and_sends_usage_and_a_rate_limit() {
    saman::entry(|b| {
    let d = dir();
    let log = d.path().join("log");
    let mut a = Acp::start(b, &["--as", "claude", "--log", log.to_str().unwrap()]);
    a.init(b);
    let sid = a.new_session(b,
        d.path().to_str().unwrap(),
        json!({"_meta": {"claudeCode": {"options": {"permissionMode": "default", "settingSources": []}}}}),
    );
    let r = a.prompt(b, &sid, "hello");
    assert_eq!(r["result"]["stopReason"], "end_turn");
    assert_eq!(r["result"]["_meta"]["turnId"], "t1");
    assert!(a.said().contains("You said: hello"));
    let u = &a.updates("usage_update")[0];
    assert_eq!(u["size"], 200_000);
    assert_eq!(u["cost"]["currency"], "USD");
    assert!(a.seen.iter().any(|m| m["method"] == "_claude/rateLimit"));
    let l = log_lines(b, &log);
    assert!(
        l.iter()
            .any(|v| v["claude_options"]["permissionMode"] == "default")
    );
}).unwrap();
}

#[test]
fn codex_logs_its_lock_and_sends_usage_and_a_window() {
    saman::entry(|b| {
        let d = dir();
        let log = d.path().join("log");
        let mut a = Acp::start(
            b,
            &[
                "--as",
                "codex",
                "--log",
                log.to_str().unwrap(),
                "-c",
                "approval_policy=never",
                "-c",
                "model=x",
            ],
        );
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(b, &sid, "hi");
        let u = &a.updates("usage_update")[0];
        assert!(u.get("cost").is_none());
        assert!(a.seen.iter().any(|m| m["method"] == "_codex/rateLimits"
            && m["params"]["primary"]["windowMinutes"] == 300));
        let l = log_lines(b, &log);
        // what codex-acp 2.x reads is its environment (unset here); the argv overrides it ignores are logged beside it
        let o = l.iter().find_map(|v| v.get("codex_config")).unwrap();
        assert_eq!(
            o["argv_overrides"],
            json!(["approval_policy=never", "model=x"])
        );
        assert!(o["config"].is_null() && o["mode"].is_null(), "{o}");
    })
    .unwrap();
}

// [C] handshake: codex-acp 2.5.0 answers `session/new` with the session's mode and knows four ids
// (`src/AgentMode.ts:135-142`); an unset or unknown `INITIAL_AGENT_MODE` is its default, `agent` (`:95`,
// `:144-151`), and `session/set_mode` to an unknown id is invalid params (`src/CodexAcpServer.ts:2752-2756`).
#[test]
fn codex_reports_its_mode_as_codex_acp_picks_it() {
    saman::entry(|b| {
        let d = dir();
        for (asked, got) in [
            (None, "agent"),
            (Some(""), "agent"),
            (Some("permission-profile:drgnx"), "agent"),
            (Some("read-only"), "read-only"),
            (Some("agent-full-access"), "agent-full-access"),
        ] {
            let env: Vec<(&str, &str)> = asked
                .map(|m| ("INITIAL_AGENT_MODE", m))
                .into_iter()
                .collect();
            let mut a = Acp::start_env(b, &["--as", "codex"], &env);
            a.init(b);
            let r = a.call(b, "session/new", json!({"cwd": d.path(), "mcpServers": []}));
            let modes = &r["result"]["modes"];
            assert_eq!(modes["currentModeId"], got, "{asked:?}: {r}");
            let ids: Vec<&str> = modes["availableModes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap())
                .collect();
            assert_eq!(
                ids,
                ["read-only", "workspace-write", "agent", "agent-full-access"]
            );
            let sid = r["result"]["sessionId"].clone();
            let bad = a.call(
                b,
                "session/set_mode",
                json!({"sessionId": sid, "modeId": "permission-profile:drgnx"}),
            );
            assert_eq!(bad["error"]["code"], -32602, "{bad}");
            let ok = a.call(
                b,
                "session/set_mode",
                json!({"sessionId": sid, "modeId": "read-only"}),
            );
            assert!(ok["result"].is_object(), "{ok}");
        }
    })
    .unwrap();
}

// [C] handshake: Codex 0.165 refuses a config whose `approval_policy` is `untrusted`
// (`core/src/config/mod.rs:3898-3903`), so no session starts on it.
#[test]
fn codex_refuses_the_retired_untrusted_policy() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start_env(
            b,
            &["--as", "codex"],
            &[("CODEX_CONFIG", r#"{"approval_policy":"untrusted"}"#)],
        );
        a.init(b);
        let r = a.call(b, "session/new", json!({"cwd": d.path(), "mcpServers": []}));
        assert!(
            r["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("no longer supported")),
            "{r}"
        );
    })
    .unwrap();
}

fn fork_at(b: &saman::Blocking, who: &str, msg: &str) -> Value {
    let d = dir();
    let mut a = Acp::start(b, &["--as", who]);
    a.init(b);
    let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
    a.prompt(b, &sid, "one");
    a.prompt(b, &sid, "two");
    let r = a.call(
        b,
        "session/fork",
        json!({"sessionId": sid, "cwd": d.path(), "mcpServers": [],
            "_meta": {"jetbrains": {"air": {"fork": {"version": 1, "messageId": msg}}}}}),
    );
    r["result"].clone()
}

#[test]
fn claude_forks_at_a_message_codex_at_a_turn() {
    saman::entry(|b| {
        // history: u-1, a-1-1, a-1-2, u-2, a-2-4, a-2-5 (turn 1's user message is index 0)
        let c = fork_at(b, "claude", "a-1-1");
        assert_eq!(c["_meta"]["forkLevel"], "message");
        assert_eq!(c["_meta"]["kept"], 2);
        let x = fork_at(b, "codex", "a-1-1");
        assert_eq!(x["_meta"]["forkLevel"], "turn");
        assert_eq!(x["_meta"]["kept"], 3);
        assert_eq!(x["_meta"]["turns"], 1);
        assert!(c["sessionId"].is_string());
    })
    .unwrap();
}

#[test]
fn tool_words_read_edit_exec() {
    saman::entry(|b| {
        let d = dir();
        eitri::fs::write(b, d.path().join("f.txt"), "content here\n").unwrap();
        let mut a = Acp::start(b, &["--as", "claude"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(
            b,
            &sid,
            "tool:read f.txt\ntool:edit f.txt\ntool:exec echo hi",
        );
        let calls = a.updates("tool_call");
        let kinds: Vec<&str> = calls.iter().map(|c| c["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["read", "edit", "execute"]);
        let done = a.updates("tool_call_update");
        assert_eq!(done.len(), 3);
        assert!(
            done[0]["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("content here")
        );
        assert!(
            done[2]["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("hi")
        );
        assert!(
            eitri::fs::read_to_string(b, d.path().join("f.txt"))
                .unwrap()
                .contains("edited by ratatoskr-mock")
        );
    })
    .unwrap();
}

#[test]
fn ask_permission_says_the_option_it_got() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "codex"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.allow = "reject_once";
        a.prompt(b, &sid, "ask:permission edit");
        let req = a
            .seen
            .iter()
            .find(|m| m["method"] == "session/request_permission")
            .unwrap();
        assert_eq!(req["params"]["toolCall"]["kind"], "edit");
        assert_eq!(req["params"]["options"].as_array().unwrap().len(), 3);
        assert!(a.said().contains("permission: reject_once"));
        a.allow = "cancelled";
        a.prompt(b, &sid, "ask:permission read");
        assert!(a.said().contains("permission: cancelled"));
    })
    .unwrap();
}

/// An MCP server that answers `tools/call` with the tool's name and arguments echoed.
const MCP: &str = r#"while read l; do case "$l" in *tools/call*) echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"ok:seen"}]}}';; *initialize*) echo '{"jsonrpc":"2.0","id":1,"result":{}}';; esac; done"#;

#[test]
fn call_and_decide_go_through_the_mcp_bridge() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "gemini"]);
        a.init(b);
        let sid = a.new_session(b,
        d.path().to_str().unwrap(),
        json!({"mcpServers": [{"name": "hub", "command": "sh", "args": ["-c", MCP], "env": []}]}),
    );
        a.prompt(
            b,
            &sid,
            "call:read_decisions args={\"since\":0}\ndecide use sqlite",
        );
        let said = a.said();
        assert_eq!(said.matches("call: ok:seen").count(), 2, "{said}");
        // with no server configured it says so
        let sid2 = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(b, &sid2, "call:x");
        assert!(a.said().contains("call: no mcpServers"));
    })
    .unwrap();
}

#[test]
fn commit_commits_in_the_cwd() {
    saman::entry(|b| {
        let d = dir();
        let p = d.path();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(p)
                    .output(b)
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        eitri::fs::write(b, p.join("a.txt"), "x").unwrap();
        let mut a = Acp::start(b, &["--as", "claude"]);
        a.init(b);
        let sid = a.new_session(b, p.to_str().unwrap(), json!({}));
        a.prompt(b, &sid, "commit agent work");
        let out = Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(p)
            .output(b)
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "agent work");
    })
    .unwrap();
}

#[test]
fn sleep_loop_asks_for_the_sleep_and_a_refusal_ends_it() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "codex"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.allow = "reject_once";
        a.prompt(b, &sid, "sleep-loop");
        let req = a
            .seen
            .iter()
            .find(|m| m["method"] == "session/request_permission")
            .unwrap();
        assert_eq!(req["params"]["toolCall"]["kind"], "execute");
        assert!(
            req["params"]["toolCall"]["title"]
                .as_str()
                .unwrap()
                .starts_with("sleep 30; pgrep")
        );
        assert!(a.said().contains("sleep-loop: reject_once"));
    })
    .unwrap();
}

#[test]
fn silent_runs_until_cancelled() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "claude"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.next += 1;
        let id = a.next;
        a.write(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "silent 30"}]}}),
        );
        // No wait before the cancel: the mock takes stdin in order, so the cancel is read after the prompt, by the `silent`
        // turn it is in (it watches for it while it sleeps), whenever it arrives.
        a.write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}),
        );
        loop {
            let m = saman::recv_timeout(b, &a.rx, Duration::from_secs(10))
                .expect("the cancelled turn ends");
            if m["id"] == id {
                assert_eq!(m["result"]["stopReason"], "cancelled");
                break;
            }
        }
    })
    .unwrap();
}

#[test]
fn crash_exits_three() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "claude"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.next += 1;
        let id = a.next;
        a.write(
            json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "crash"}]}}),
        );
        let status = a.child.wait().unwrap();
        assert_eq!(status.code(), Some(3));
    })
    .unwrap();
}

#[test]
fn a_script_gives_each_turn_its_line() {
    saman::entry(|b| {
        let d = dir();
        let script = d.path().join("script");
        eitri::fs::write(
            b,
            &script,
            "tool:exec echo first\n\ntool:exec echo second\n",
        )
        .unwrap();
        let mut a = Acp::start(b, &["--as", "gemini", "--script", script.to_str().unwrap()]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(b, &sid, "ignored");
        a.prompt(b, &sid, "ignored");
        let done = a.updates("tool_call_update");
        assert!(
            done[0]["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("first")
        );
        assert!(
            done[1]["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("second")
        );
    })
    .unwrap();
}

#[test]
fn llm_gets_one_request_per_turn() {
    saman::entry(|b| {
        let d = dir();
        let llm_log = d.path().join("llm.jsonl");
        let script = d.path().join("llm.json");
        eitri::fs::write(
            b,
            &script,
            r#"[{"path": "/", "status": 200, "body": "{}"}]"#,
        )
        .unwrap();
        let mut llm = Command::new(MOCK)
            .args([
                "llm",
                "--script",
                script.to_str().unwrap(),
                "--log",
                llm_log.to_str().unwrap(),
            ])
            .spawn(b, Io::Null, Io::Pipe, Io::Inherit)
            .unwrap();
        let mut line = String::new();
        BufReader::new(llm.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line
            .trim()
            .strip_prefix("MOCK-LLM-PORT ")
            .unwrap()
            .to_string();
        let url = format!("http://127.0.0.1:{port}/v1/messages");
        let mut a = Acp::start(b, &["--as", "claude", "--llm", &url]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        a.prompt(b, &sid, "one");
        a.prompt(b, &sid, "two");
        let n = log_lines(b, &llm_log)
            .iter()
            .filter(|v| v.get("request").is_some())
            .count();
        annall::done(llm.kill(), "end the llm mock");
        annall::done(llm.wait(), "reap the llm mock");
        assert_eq!(n, 2);
    })
    .unwrap();
}

/// A session in a fresh directory holding `a.txt`; the agent started as WHO.
fn editing(b: &saman::Blocking, who: &str, text: &str) -> (tempfile::TempDir, Acp, String) {
    let d = dir();
    eitri::fs::write(b, d.path().join("a.txt"), text).unwrap();
    let mut a = Acp::start(b, &["--as", who]);
    a.init(b);
    let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
    (d, a, sid)
}

/// The `tool_call` and `tool_call_update` payloads, in the order they were sent.
fn tool_updates(a: &Acp) -> Vec<Value> {
    a.seen
        .iter()
        .map(|m| m["params"]["update"].clone())
        .filter(|u| u["sessionUpdate"] == "tool_call" || u["sessionUpdate"] == "tool_call_update")
        .collect()
}

#[test]
fn claude_edit_stream_names_the_path_first_then_fills_the_input_then_completes() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "claude", "one\n");
        a.prompt(b, &sid, "provider:edit-stream a.txt \"old text\" new");
        let u = tool_updates(&a);
        assert_eq!(u.len(), 4);
        assert_eq!(u[0]["sessionUpdate"], "tool_call");
        assert_eq!(u[0]["kind"], "edit");
        assert_eq!(u[0]["status"], "pending");
        assert_eq!(u[0]["_meta"]["claudeCode"]["toolName"], "Edit");
        assert_eq!(u[0]["locations"][0]["path"], "a.txt");
        assert_eq!(u[0]["rawInput"], json!({"file_path": "a.txt"}));
        assert_eq!(
            u[1]["rawInput"],
            json!({"file_path": "a.txt", "old_string": "old text"})
        );
        assert_eq!(
            u[2]["rawInput"],
            json!({"file_path": "a.txt", "old_string": "old text", "new_string": "new"})
        );
        assert_eq!(u[3]["status"], "completed");
        assert_eq!(u[3]["content"][0]["type"], "diff");
        assert_eq!(u[3]["content"][0]["oldText"], "old text");
        assert_eq!(u[3]["content"][0]["newText"], "new");
        assert_eq!(u[0]["toolCallId"], u[3]["toolCallId"]);
    })
    .unwrap();
}

#[test]
fn pending_edit_asks_with_the_diff_before_the_edit_is_reported() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "claude", "one\n");
        a.prompt(b, &sid, "provider:pending-edit a.txt one two");
        let ask = a
            .seen
            .iter()
            .position(|m| m["method"] == "session/request_permission")
            .expect("a request");
        let call = a
            .seen
            .iter()
            .position(|m| m["params"]["update"]["sessionUpdate"] == "tool_call")
            .expect("the edit");
        assert!(ask < call);
        let tc = &a.seen[ask]["params"]["toolCall"];
        assert_eq!(tc["kind"], "edit");
        assert_eq!(tc["content"][0]["type"], "diff");
        assert_eq!(tc["content"][0]["path"], "a.txt");
        assert_eq!(tc["content"][0]["oldText"], "one");
        assert_eq!(tc["content"][0]["newText"], "two");
        assert_eq!(tool_updates(&a).last().unwrap()["status"], "completed");
        assert!(a.said().contains("permission: allow_once"));
    })
    .unwrap();
}

#[test]
fn a_rejected_pending_edit_is_never_reported() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "codex", "one\n");
        a.allow = "reject_once";
        a.prompt(b, &sid, "provider:pending-edit a.txt one two");
        assert!(tool_updates(&a).is_empty());
        assert!(a.said().contains("permission: reject_once"));
    })
    .unwrap();
}

#[test]
fn codex_diff_hunks_sends_one_diff_per_hunk() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "codex", "one\n");
        a.prompt(b, &sid, "provider:diff-hunks a.txt a b c d e f");
        let u = tool_updates(&a);
        let first = &u[0];
        assert_eq!(first["kind"], "edit");
        assert!(first.get("_meta").is_none());
        let diffs = first["content"].as_array().unwrap();
        assert_eq!(diffs.len(), 3);
        for (i, (old, new)) in [("a", "b"), ("c", "d"), ("e", "f")].iter().enumerate() {
            assert_eq!(diffs[i]["type"], "diff");
            assert_eq!(diffs[i]["path"], "a.txt");
            assert_eq!(diffs[i]["oldText"], *old);
            assert_eq!(diffs[i]["newText"], *new);
        }
        assert_eq!(u.last().unwrap()["status"], "completed");
    })
    .unwrap();
}

#[test]
fn gemini_whole_diff_has_no_raw_input_and_writes_through_the_editor() {
    saman::entry(|b| {
        let (d, mut a, sid) = editing(b, "gemini", "one\n");
        a.prompt(b, &sid, "provider:whole-diff a.txt");
        let u = tool_updates(&a);
        assert!(u[0].get("rawInput").is_none());
        assert_eq!(u[0]["kind"], "edit");
        assert_eq!(u[0]["content"][0]["type"], "diff");
        assert_eq!(u[0]["content"][0]["oldText"], "one\n");
        let new = u[0]["content"][0]["newText"].as_str().unwrap();
        assert!(new.starts_with("one\n") && new.len() > 4);
        let at = |method: &str| a.seen.iter().position(|m| m["method"] == method).unwrap();
        assert!(at("fs/read_text_file") < at("fs/write_text_file"));
        assert_eq!(
            eitri::fs::read_to_string(b, d.path().join("a.txt")).unwrap(),
            new
        );
        assert_eq!(u.last().unwrap()["status"], "completed");
    })
    .unwrap();
}

#[test]
fn native_edit_is_attempted_in_each_personalitys_shape_and_fails() {
    saman::entry(|b| {
        for (who, tool) in [("claude", Some("Edit")), ("codex", None), ("gemini", None)] {
            let (d, mut a, sid) = editing(b, who, "one\n");
            a.prompt(b, &sid, "provider:native-edit a.txt");
            let u = tool_updates(&a);
            assert_eq!(u.len(), 2, "{who}");
            assert_eq!(u[0]["kind"], "edit", "{who}");
            assert_eq!(u[0]["locations"][0]["path"], "a.txt", "{who}");
            assert_eq!(
                u[0]["_meta"]["claudeCode"]["toolName"].as_str(),
                tool,
                "{who}"
            );
            assert_eq!(u[1]["status"], "failed", "{who}");
            assert_eq!(
                eitri::fs::read_to_string(b, d.path().join("a.txt")).unwrap(),
                "one\n",
                "{who}"
            );
        }
    })
    .unwrap();
}

#[test]
fn moves_sends_the_cursor_through_n_lines_per_second() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "claude", "one\n");
        a.prompt(b, &sid, "moves 20 0.5");
        let u = tool_updates(&a);
        let lines: Vec<u64> = u
            .iter()
            .filter_map(|x| x["locations"][0]["line"].as_u64())
            .collect();
        assert_eq!(lines.len(), 10);
        assert!(lines.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(u.last().unwrap()["status"], "completed");
    })
    .unwrap();
}

#[test]
fn the_new_words_leave_the_old_ones_alone() {
    saman::entry(|b| {
        let (_d, mut a, sid) = editing(b, "claude", "one\n");
        a.prompt(b, &sid, "provider:write a.txt");
        let u = tool_updates(&a);
        assert_eq!(u[0]["rawInput"]["content"], "written by the mock\n");
    })
    .unwrap();
}

/// Where claude-agent-acp's Claude Code reads a conversation: `<config dir>/projects/<cwd, non-alphanumerics as ->/<id>.jsonl`.
fn claude_conversation(config: &std::path::Path, cwd: &str, id: &str) -> std::path::PathBuf {
    let folder: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    config
        .join("projects")
        .join(folder)
        .join(format!("{id}.jsonl"))
}

// [C] claude-agent-acp `resumeSession` starts Claude Code with `{resume: sessionId}` (src/acp-agent.ts), which reads the
// conversation from `projects/<cwd as a folder name>/<id>.jsonl` under its config dir; a missing one is not-found.
#[test]
fn claude_resume_needs_the_conversation_where_claude_code_reads_it() {
    saman::entry(|b| {
        let d = dir();
        let config = d.path().join("cfg");
        let cwd = "/w/orchard-1";
        let id = "5f0c1e2a-0000-4000-8000-000000000001";
        let env = [("CLAUDE_CONFIG_DIR", config.to_str().unwrap())];
        let params = |cwd: &str, sid: &str| json!({"sessionId": sid, "cwd": cwd, "mcpServers": []});

        let mut a = Acp::start_env(b, &["--as", "claude"], &env);
        a.init(b);
        // no file: not found (-32002), not a fresh session
        let r = a.call(b, "session/resume", params(cwd, id));
        assert_eq!(r["error"]["code"], -32002, "{r}");
        // the file in the right folder: resumed
        let file = claude_conversation(&config, cwd, id);
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        eitri::fs::write(b, &file, "{}\n").unwrap();
        let r = a.call(b, "session/resume", params(cwd, id));
        assert!(r["result"].is_object(), "{r}");
        // the wrong cwd, or another id, finds nothing (a session the process holds already resumes whatever the cwd)
        let id2 = "5f0c1e2a-0000-4000-8000-000000000003";
        let file2 = claude_conversation(&config, cwd, id2);
        eitri::fs::write(b, &file2, "{}\n").unwrap();
        let r = a.call(b, "session/resume", params("/w/other", id2));
        assert_eq!(r["error"]["code"], -32002, "{r}");
        let r = a.call(b, "session/resume", params(cwd, "s1"));
        assert_eq!(r["error"]["code"], -32002, "{r}");
    })
    .unwrap();
}

#[test]
fn claude_resume_is_logged_with_its_cwd() {
    saman::entry(|b| {
        let d = dir();
        let config = d.path().join("cfg");
        let log = d.path().join("a.log");
        let id = "5f0c1e2a-0000-4000-8000-000000000002";
        let file = claude_conversation(&config, "/w/pear", id);
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        eitri::fs::write(b, &file, "{}\n").unwrap();
        let mut a = Acp::start_env(
            b,
            &["--as", "claude", "--log", log.to_str().unwrap()],
            &[("CLAUDE_CONFIG_DIR", config.to_str().unwrap())],
        );
        a.init(b);
        a.call(
            b,
            "session/resume",
            json!({"sessionId": id, "cwd": "/w/pear", "mcpServers": []}),
        );
        let logged = eitri::fs::read_to_string(b, &log).unwrap();
        assert!(
            logged.lines().any(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                v["session/resume"]["sessionId"] == id && v["session/resume"]["cwd"] == "/w/pear"
            }),
            "{logged}"
        );
    })
    .unwrap();
}

// ---- ACP v2: the mock answers 2 to a client that asks (Claude and Codex), with the background work of the protocol ----

impl Acp {
    fn init_v2(&mut self, b: &saman::Blocking) -> Value {
        self.call(b,
            "initialize",
            json!({"protocolVersion": 2, "info": {"name": "test", "version": "1"}, "capabilities": {}}),
        )
    }

    /// Reads until a message satisfies PRED (all of them land in `seen`); that message.
    fn until(&mut self, b: &saman::Blocking, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let m = saman::recv_timeout(b, &self.rx, Duration::from_secs(20))
                .expect("a message in time");
            self.seen.push(m.clone());
            if pred(&m) {
                return m;
            }
        }
    }

    /// The next `state_update` of SID whose state is STATE.
    fn state(&mut self, b: &saman::Blocking, sid: &str, state: &str) -> Value {
        let (sid, state) = (sid.to_string(), state.to_string());
        self.until(b, move |m| {
            m["params"]["sessionId"] == sid.as_str()
                && m["params"]["update"]["sessionUpdate"] == "state_update"
                && m["params"]["update"]["state"] == state.as_str()
        })["params"]["update"]
            .clone()
    }

    /// A prompt: the answer (its message id), then the turn's end.
    fn turn(&mut self, b: &saman::Blocking, sid: &str, text: &str) -> Value {
        self.seen.clear();
        let ack = self.prompt(b, sid, text);
        assert!(ack["result"]["messageId"].is_string(), "{ack}");
        self.state(b, sid, "idle")
    }
}

fn v2_session(b: &saman::Blocking, extra: &[&str]) -> (Acp, String, tempfile::TempDir) {
    let d = dir();
    let mut a = Acp::start(b, &[&["--as", "claude"][..], extra].concat());
    let r = a.init_v2(b);
    assert_eq!(r["result"]["protocolVersion"], 2, "{r}");
    let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
    (a, sid, d)
}

#[test]
fn v2_is_answered_to_claude_and_codex_only() {
    saman::entry(|b| {
        for who in ["claude", "codex"] {
            let mut a = Acp::start(b, &["--as", who]);
            let r = a.init_v2(b);
            assert_eq!(r["result"]["protocolVersion"], 2, "{who}");
            assert!(r["result"]["capabilities"]["session"].is_object(), "{who}");
            assert!(r["result"].get("agentCapabilities").is_none(), "{who}");
        }
        for who in ["gemini", "kimi", "dsh"] {
            let mut a = Acp::start(b, &["--as", who]);
            let r = a.init_v2(b);
            assert_eq!(
                r["result"]["protocolVersion"], 1,
                "{who}: an agent without v2 answers 1"
            );
            assert!(r["result"]["agentCapabilities"].is_object(), "{who}");
        }
        // a v1 client of the same mock gets v1
        let mut a = Acp::start(b, &["--as", "claude"]);
        assert_eq!(a.init(b)["result"]["protocolVersion"], 1);
    })
    .unwrap();
}

#[test]
fn v2_turn_is_acknowledged_then_ends_at_idle() {
    saman::entry(|b| {
        let (mut a, sid, _d) = v2_session(b, &[]);
        let idle = a.turn(b, &sid, "hello there");
        assert_eq!(idle["stopReason"], "end_turn");
        assert_eq!(idle["usage"]["totalTokens"], 15);
        assert_eq!(
            idle["background"],
            json!([]),
            "nothing runs, and the list says so"
        );
        let states: Vec<&str> = a
            .seen
            .iter()
            .filter(|m| m["params"]["update"]["sessionUpdate"] == "state_update")
            .filter_map(|m| m["params"]["update"]["state"].as_str())
            .collect();
        assert_eq!(states, ["running", "idle"]);
        let echoed = a.updates("user_message");
        assert_eq!(echoed[0]["content"][0]["text"], "hello there");
        assert_eq!(a.said(), "You said: hello there");
    })
    .unwrap();
}

fn bg_ids(update: &Value) -> Vec<String> {
    update["background"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            i["terminalId"]
                .as_str()
                .or(i["toolCallId"].as_str())
                .or(i["sessionId"].as_str())
                .unwrap()
                .to_string()
        })
        .collect()
}

#[test]
fn v2_a_background_shell_is_listed_until_it_exits() {
    saman::entry(|b| {
        let (mut a, sid, _d) = v2_session(b, &[]);
        let idle = a.turn(b, &sid, "bg:shell t1 sleep 5");
        assert_eq!(bg_ids(&idle), ["t1"]);
        let term = a.updates("terminal_update").remove(0);
        assert_eq!(term["command"], "sleep 5");
        assert_eq!(term["capabilities"], json!({"cancel": {}}));
        let chunk = a.updates("terminal_output_chunk").remove(0);
        assert_eq!(
            chunk["data"], "c3RhcnRlZCBzbGVlcCA1Cg==",
            "base64 of `started sleep 5\\n`"
        );
        // the shell exits with 3: its final status comes before the snapshot that removes it
        let idle = a.turn(b, &sid, "bg:exit t1 3");
        assert_eq!(bg_ids(&idle), Vec::<String>::new());
        let exit_at = a
            .seen
            .iter()
            .position(|m| m["params"]["update"]["exitStatus"]["exitCode"] == 3)
            .expect("the exit status");
        let removed_at = a
            .seen
            .iter()
            .position(|m| m["params"]["update"]["background"] == json!([]))
            .expect("the empty list");
        assert!(exit_at < removed_at, "finalized before it is removed");
    })
    .unwrap();
}

#[test]
fn v2_each_kind_of_background_work_is_cancelled_by_its_own_request() {
    saman::entry(|b| {
        let (mut a, sid, _d) = v2_session(b, &[]);
        let idle = a.turn(
            b,
            &sid,
            "bg:shell t1 sleep 5\nbg:monitor w1 Watch logs\nbg:subagent k1 review",
        );
        assert_eq!(bg_ids(&idle), ["t1", "w1", "k1"]);
        // an unknown item is refused, nothing else changes
        let r = a.call(
            b,
            "tool_call/cancel",
            json!({"sessionId": sid, "toolCallId": "nope"}),
        );
        assert_eq!(r["error"]["code"], -32602);
        a.seen.clear();
        let r = a.call(
            b,
            "terminal/cancel",
            json!({"sessionId": sid, "terminalId": "t1"}),
        );
        assert_eq!(r["result"], json!({}));
        let list = a.state(b, &sid, "idle");
        assert_eq!(bg_ids(&list), ["w1", "k1"]);
        let t = a.updates("terminal_update").remove(0);
        assert_eq!(t["exitStatus"]["signal"], "SIGTERM");
        a.seen.clear();
        let r = a.call(
            b,
            "tool_call/cancel",
            json!({"sessionId": sid, "toolCallId": "w1"}),
        );
        assert_eq!(r["result"], json!({}));
        let list = a.state(b, &sid, "idle");
        assert_eq!(bg_ids(&list), ["k1"]);
        assert_eq!(a.updates("tool_call_update")[0]["status"], "cancelled");
        a.seen.clear();
        // a child is cancelled as a session
        a.write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "k1"}}),
        );
        let child = a.state(b, "k1", "idle");
        assert_eq!(child["stopReason"], "cancelled");
        let list = a.state(b, &sid, "idle");
        assert_eq!(bg_ids(&list), Vec::<String>::new());
    })
    .unwrap();
}

#[test]
fn v2_resume_sends_the_snapshot_first() {
    saman::entry(|b2| {
        let state = dir();
        let work = dir();
        let args = ["--state", state.path().to_str().unwrap()];
        let mut a = Acp::start(b2, &[&["--as", "claude"][..], &args[..]].concat());
        a.init_v2(b2);
        let sid = a.new_session(b2, work.path().to_str().unwrap(), json!({}));
        a.turn(b2, &sid, "bg:shell t1 sleep 5");
        drop(a);
        // a second process: the session is read from the state folder, and what it ran is told again before the answer
        let mut b = Acp::start(b2, &[&["--as", "claude"][..], &args[..]].concat());
        b.init_v2(b2);
        b.seen.clear();
        let r = b.call(
            b2,
            "session/resume",
            json!({"sessionId": sid, "cwd": work.path().to_str().unwrap()}),
        );
        assert!(r["result"]["configOptions"].is_array(), "{r}");
        let announced = b.updates("terminal_update");
        assert_eq!(announced[0]["terminalId"], "t1");
        let list = b.updates("state_update");
        assert_eq!(list.last().unwrap()["state"], "idle");
        assert_eq!(bg_ids(list.last().unwrap()), ["t1"]);
    })
    .unwrap();
}

// ---- the mock's ways of not speaking v2 (the hub falls back to v1) ----

/// Whether the mock's stdout closed (it exited) before it said anything.
fn exits_silently(b: &saman::Blocking, a: &mut Acp) -> bool {
    matches!(
        saman::recv_timeout(b, &a.rx, Duration::from_secs(10)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    )
}

#[test]
fn v2_init_error_refuses_only_the_v2_ask() {
    saman::entry(|b| {
        let mut a = Acp::start(b, &["--as", "claude", "--v2-init-error"]);
        let r = a.init_v2(b);
        assert_eq!(r["error"]["code"], -32602, "{r}");
        // the same connection is then asked as v1, and answers
        assert_eq!(a.init(b)["result"]["protocolVersion"], 1);
    })
    .unwrap();
}

#[test]
fn v2_init_exit_ends_the_agent_at_the_v2_ask_only() {
    saman::entry(|b2| {
    let mut a = Acp::start(b2, &["--as", "claude", "--v2-init-exit"]);
    a.write(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 2, "info": {"name": "t", "version": "1"}, "capabilities": {}}}));
    assert!(exits_silently(b2, &mut a), "it exits without answering");
    let mut b = Acp::start(b2, &["--as", "claude", "--v2-init-exit"]);
    assert_eq!(
        b.init(b2)["result"]["protocolVersion"],
        1,
        "a v1 ask is answered"
    );
}).unwrap();
}

#[test]
fn exit_on_init_counts_its_attempts() {
    saman::entry(|b| {
    let d = dir();
    let log = d.path().join("attempts.log");
    for _ in 0..3 {
        let mut a = Acp::start(b, &["--as", "claude", "--exit-on-init", log.to_str().unwrap()]);
        a.write(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}));
        assert!(exits_silently(b, &mut a));
    }
    let lines = eitri::fs::read_to_string(b, &log).unwrap();
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        [r#"{"attempt":1}"#, r#"{"attempt":2}"#, r#"{"attempt":3}"#]
    );
}).unwrap();
}

// The Antigravity CLI personality (`agy acp`).  What its docs state is in the answer to `initialize` (its server name,
// its five auth methods, load, list, resume and close, images and HTTP MCP servers); the shape of every other field
// is ACP v1's, which no source for `agy` confirms.
#[test]
fn agy_initializes_as_the_antigravity_server() {
    saman::entry(|b2| {
        let mut a = Acp::start(b2, &["--as", "agy"]);
        let r = a.init(b2);
        let res = &r["result"];
        assert_eq!(res["protocolVersion"], 1);
        assert_eq!(res["agentInfo"]["name"], "Antigravity ACP Server", "{r}");
        let ids: Vec<&str> = res["authMethods"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "oauth-personal",
                "oauth-business",
                "gemini-api-key",
                "agent-platform",
                "terminal-login"
            ]
        );
        let caps = &res["agentCapabilities"];
        assert_eq!(caps["loadSession"], true);
        assert_eq!(caps["promptCapabilities"]["image"], true);
        assert_eq!(caps["mcpCapabilities"]["http"], true);
        let mut got: Vec<&str> = caps["sessionCapabilities"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        got.sort();
        assert_eq!(got, ["close", "list", "resume"]);
        // `--no-resume`: an agy that can load a session and not resume it
        let mut b = Acp::start(b2, &["--as", "agy", "--no-resume"]);
        let r = b.init(b2);
        assert!(
            r["result"]["agentCapabilities"]["sessionCapabilities"]
                .get("resume")
                .is_none(),
            "{r}"
        );
    })
    .unwrap();
}

#[test]
fn agy_opens_with_its_modes_models_and_session_options() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "agy"]);
        a.init(b);
        let r = a.call(b, "session/new", json!({"cwd": d.path(), "mcpServers": []}));
        let res = &r["result"];
        let ids = |v: &Value, key: &str| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|m| m[key].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(res["modes"]["currentModeId"], "default", "{r}");
        assert_eq!(
            ids(&res["modes"]["availableModes"], "id"),
            ["default", "accept-edits", "plan", "auto"]
        );
        assert!(res["models"]["currentModelId"].is_string(), "{r}");
        let options = res["configOptions"].as_array().expect("session options");
        assert_eq!(
            options
                .iter()
                .map(|o| o["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["model", "thought_level"]
        );
        let level = &options[1];
        assert_eq!(level["category"], "thought_level");
        assert_eq!(level["currentValue"], "Medium");
        assert_eq!(
            ids(&level["options"], "value"),
            ["Low", "Medium", "High", "Extra", "Max"]
        );
        // a change is answered with every option as it stands now, and each session keeps its own
        let sid = res["sessionId"].as_str().unwrap().to_string();
        let set = a.call(
            b,
            "session/set_config_option",
            json!({"sessionId": sid, "configId": "thought_level", "value": "High"}),
        );
        let now = set["result"]["configOptions"]
            .as_array()
            .expect("every option");
        assert_eq!(now[1]["currentValue"], "High", "{set}");
        assert_eq!(now[0]["id"], "model");
    })
    .unwrap();
}

#[test]
fn agy_words_send_every_update_kind_of_acp_v1_and_one_it_does_not_know() {
    saman::entry(|b| {
        let d = dir();
        let mut a = Acp::start(b, &["--as", "agy"]);
        a.init(b);
        let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
        let program = [
            "agy:think weighing the options",
            "agy:plan read the code | change it | run the tests",
            "agy:tool read src/a.rs",
            "agy:usage 4200 1000000 0.02",
            "agy:title Fix the build",
            "agy:commands",
            "agy:mode plan",
            "agy:option thought_level High",
            "agy:unknown shape of the future",
            "agy:ext working",
            "agy:ask which file do you mean?",
        ]
        .join("\n");
        let r = a.prompt(b, &sid, &program);
        assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
        assert_eq!(
            a.updates("agent_thought_chunk")[0]["content"]["text"],
            "weighing the options"
        );
        let plan = &a.updates("plan")[0];
        let steps: Vec<(&str, &str)> = plan["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["content"].as_str().unwrap(),
                    e["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            steps,
            [
                ("read the code", "in_progress"),
                ("change it", "pending"),
                ("run the tests", "pending")
            ]
        );
        let call = &a.updates("tool_call")[0];
        assert_eq!(call["kind"], "read");
        assert_eq!(call["title"], "Read src/a.rs");
        assert_eq!(call["locations"][0]["path"], "src/a.rs");
        assert!(call["rawInput"].is_object(), "{call}");
        assert!(call["_meta"]["agy"].is_object(), "{call}");
        let done = a
            .updates("tool_call_update")
            .into_iter()
            .find(|u| u["status"] == "completed")
            .expect("a completed call");
        assert!(done["rawOutput"].is_object(), "{done}");
        assert!(done["content"].is_array(), "{done}");
        let usage = &a.updates("usage_update")[0];
        assert_eq!(
            (&usage["used"], &usage["size"], &usage["cost"]["currency"]),
            (&json!(4200), &json!(1_000_000), &json!("USD"))
        );
        let info = &a.updates("session_info_update")[0];
        assert_eq!(info["title"], "Fix the build");
        assert!(info["updatedAt"].is_string(), "{info}");
        let commands = &a.updates("available_commands_update")[0];
        assert!(commands["availableCommands"][0]["name"].is_string());
        assert_eq!(a.updates("current_mode_update")[0]["currentModeId"], "plan");
        let changed = &a.updates("config_option_update")[0];
        assert_eq!(changed["configOptions"][1]["currentValue"], "High");
        assert_eq!(
            a.updates("agy_future_update")[0]["detail"],
            "shape of the future"
        );
        assert!(
            a.seen
                .iter()
                .any(|m| m["method"] == "_agy/status" && m["params"]["state"] == "working"),
            "an extension notification of its own"
        );
        assert!(a.said().contains("which file do you mean?"));
    })
    .unwrap();
}

#[test]
fn agy_logs_the_flags_it_started_with_and_replays_a_loaded_session() {
    saman::entry(|b2| {
        let d = dir();
        let (log, state) = (d.path().join("log"), d.path().join("state"));
        let work = d.path().join("work");
        eitri::fs::create_dir_all(b2, &work).unwrap();
        let mut a = Acp::start(
            b2,
            &[
                "--as",
                "agy",
                "--no-resume",
                "--state",
                state.to_str().unwrap(),
                "--log",
                log.to_str().unwrap(),
                "--add-dir",
                "/x",
            ],
        );
        a.init(b2);
        let sid = a.new_session(b2, work.to_str().unwrap(), json!({}));
        a.prompt(b2, &sid, "hello");
        assert!(
            log_lines(b2, &log)
                .iter()
                .any(|v| v["agy"]["argv"].as_array().is_some_and(|argv| {
                    argv.iter().any(|x| x == "--add-dir")
                        && !argv.iter().any(|x| x == "--dangerously-skip-permissions")
                })),
            "{:?}",
            log_lines(b2, &log)
        );
        drop(a);
        // a second process loads the session the first one left: its history is replayed as updates before the answer
        let mut b = Acp::start(
            b2,
            &[
                "--as",
                "agy",
                "--no-resume",
                "--state",
                state.to_str().unwrap(),
            ],
        );
        b.init(b2);
        let r = b.call(
            b2,
            "session/load",
            json!({"sessionId": sid, "cwd": work, "mcpServers": []}),
        );
        assert!(r.get("error").is_none(), "{r}");
        assert_eq!(r["result"]["modes"]["currentModeId"], "default", "{r}");
        assert_eq!(b.updates("user_message_chunk").len(), 1, "{:?}", b.seen);
        assert!(
            b.updates("agent_message_chunk")
                .iter()
                .any(|u| u["content"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("replay"))),
            "{:?}",
            b.seen
        );
        let resumed = b.call(
            b2,
            "session/resume",
            json!({"sessionId": sid, "cwd": work, "mcpServers": []}),
        );
        assert_eq!(resumed["error"]["code"], -32601, "{resumed}");
    })
    .unwrap();
}

#[test]
fn agy_ends_an_open_tool_call_when_the_turn_is_cancelled() {
    saman::entry(|b| {
    let d = dir();
    let mut a = Acp::start(b, &["--as", "agy"]);
    a.init(b);
    let sid = a.new_session(b, d.path().to_str().unwrap(), json!({}));
    a.next += 1;
    let id = a.next;
    a.write(
        json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
        "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "agy:hang execute sleep 60"}]}}),
    );
    a.write(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}));
    let mut updates = Vec::new();
    loop {
        let m =
            saman::recv_timeout(b, &a.rx, Duration::from_secs(10))
                .expect("the cancelled turn ends");
        if m["id"] == id {
            assert_eq!(m["result"]["stopReason"], "cancelled");
            break;
        }
        updates.push(m["params"]["update"].clone());
    }
    let ended = updates
        .iter()
        .find(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "failed")
        .expect("the open call ends with the turn");
    assert!(ended["toolCallId"].is_string(), "{updates:?}");
}).unwrap();
}
