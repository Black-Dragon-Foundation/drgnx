//! The folders that hold only records (`agents.record-folders`) through a real hub: an agent's Write (the hook), its
//! shell redirect and its `change` are refused and write nothing, the user's `change` writes, and the user's
//! `edit-records` grant opens the folder.
//!
//! test-pattern: handshake (C): the hub answers a ping when it is ready; the bridge of an outside agent answers each
//! tool call. The bridge is that of [`crate::control`], so the test needs the test hooks.
#![cfg(feature = "test-hooks")]

use crate::agents_hook::{hook_call, hub_with};
use crate::control::{Bridge, tool_text};
use crate::support::{Client, FAILED_AFTER, Root};
use serde_json::{Value, json};
use std::path::Path;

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

fn call(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    c.answer(id).0
}

/// The text of the answer to one `change` call of the agent.
fn change(b: &saman::Blocking, bridge: &mut Bridge, id: u64, path: &str, new: Value) -> String {
    let mut one = new;
    one["path"] = json!(path);
    bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "change", "arguments": {"op": "edit", "args": {"changes": [one], "commit": true}}}}));
    let answer = bridge.answer(b, id, FAILED_AFTER).unwrap();
    tool_text(&answer)
}

fn deny_of(b: &saman::Blocking, root: &Root, proj: &Path, event: &str, input: &Value) -> String {
    let (code, out) = hook_call(b, root, proj, event, input);
    assert_eq!(code, 0);
    out
}

/// The user's yes is the user's: a program that an agent started connects as the user and is still refused it.
#[test]
fn a_program_of_an_agent_approves_no_task() {
    saman::entry(|b| {
        let (root, proj, hub) = hub_with(b, "");
        git(b, &proj, &["init", "-q"]);
        let mut c = Client::open(b, &root.socket(b));
        c.hello(b, &root.socket(b));
        let made = call(
            &mut c,
            1,
            "tasks/write",
            json!({"op": "create", "title": "x", "cwd": proj}),
        );
        let id = made["result"]["id"].as_str().unwrap_or_default().to_owned();
        assert!(!id.is_empty(), "{made}");
        let approve = json!({"task": id, "gate": "plan"});
        // with no agent, this process is the user
        let a = call(&mut c, 2, "tasks/approve", approve.clone());
        assert!(a["error"].is_null(), "{a}");
        // the bridge's parent, this process, is an agent from now: so are the programs it starts
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let a = call(&mut c, 3, "tasks/approve", approve);
        assert!(
            a["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("Only you can approve a task")),
            "{a}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// The rules of a project are the user's: a program that an agent started is refused each method on them.
#[test]
fn a_program_of_an_agent_makes_no_rule() {
    saman::entry(|b| {
        let (root, proj, hub) = hub_with(b, "");
        git(b, &proj, &["init", "-q"]);
        git(b, &proj, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let mut c = Client::open(b, &root.socket(b));
        c.hello(b, &root.socket(b));
        let add = json!({"folder": proj, "command": "cargo test"});
        // with no agent, this process is the user
        let a = call(&mut c, 1, "agents/rules/add", add.clone());
        assert!(a["error"].is_null(), "{a}");
        let rule = a["result"]["added"][0].clone();
        // the bridge's parent, this process, is an agent from now: so are the programs it starts
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let calls = [
            ("agents/rules/add", add),
            ("agents/rules/add", json!({"folder": proj, "replace": rule})),
            ("agents/rules/list", json!({"folder": proj})),
            ("agents/rules/remove", json!({"id": rule})),
            ("agents/rules/restore", json!({"id": rule})),
        ];
        for (id, (method, params)) in (2..).zip(calls) {
            let a = call(&mut c, id, method, params);
            assert!(
                a["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("Only you can")),
                "{method}: {a}"
            );
        }
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn an_agent_writes_no_md_file_into_a_folder_of_records() {
    saman::entry(|b| {
        let (root, proj, hub) = hub_with(b, "agents.record-folders = [\"docs/plans\"]\n");
        eitri::fs::create_dir_all(b, proj.join("docs/plans")).unwrap();
        eitri::fs::write(b, proj.join("docs/plans/old.md"), "# Old\n").unwrap();
        git(b, &proj, &["init", "-q"]);
        git(b, &proj, &["add", "-A"]);
        git(b, &proj, &["commit", "-q", "-m", "one"]);
        let mut c = Client::open(b, &root.socket(b));
        c.hello(b, &root.socket(b));
        let bound = call(
            &mut c,
            1,
            "outside/bind",
            json!({"kind": "test", "root": proj, "role": "worker"}),
        );
        assert!(bound["error"].is_null(), "{bound}");
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);

        // `change`: a new file and a change of an old one; a file outside the folder is written
        let said = change(
            b,
            &mut bridge,
            10,
            "docs/plans/new.md",
            json!({"create": true, "new": "x\n"}),
        );
        assert!(said.contains("work op=plan_write"), "{said}");
        assert!(!eitri::fs::is_file(b, proj.join("docs/plans/new.md")));
        let said = change(
            b,
            &mut bridge,
            11,
            "docs/plans/old.md",
            json!({"old": "Old", "new": "New"}),
        );
        assert!(said.contains("work op=plan_write"), "{said}");
        let old = eitri::read_string(b, &proj.join("docs/plans/old.md"), 1 << 10).unwrap();
        assert_eq!(old, "# Old\n");
        let said = change(
            b,
            &mut bridge,
            12,
            "docs/guide.md",
            json!({"create": true, "new": "x\n"}),
        );
        assert!(eitri::fs::is_file(b, proj.join("docs/guide.md")), "{said}");

        // the user's own `change` is never refused
        let a = call(
            &mut c,
            2,
            "change/edit",
            json!({"root": proj, "session": "s-user", "commit": true,
                   "changes": [{"path": "docs/plans/user.md", "create": true, "new": "x\n"}]}),
        );
        assert_eq!(a["result"]["refused"], false, "{a}");
        assert!(
            eitri::fs::is_file(b, proj.join("docs/plans/user.md")),
            "{a}"
        );

        // the hook: a Write, and the two shell writes it reads
        let write = json!({"tool_name": "Write", "session_id": "s-rec", "cwd": proj,
            "tool_input": {"file_path": proj.join("docs/plans/hook.md"), "content": "x"}});
        let out = deny_of(b, &root, &proj, "pre-edit", &write);
        assert!(out.contains("work op=records_write"), "{out}");
        for command in [
            "echo x > docs/plans/a.md",
            "cd docs && echo x | tee -a plans/a.md",
        ] {
            let bash = json!({"tool_name": "Bash", "session_id": "s-rec", "cwd": proj,
                "tool_input": {"command": command}});
            let out = deny_of(b, &root, &proj, "pre-bash", &bash);
            assert!(out.contains("work op=note"), "{command}: {out}");
        }

        // a program that no hook can read: the file it left is told after the command, and stays
        let bash = json!({"tool_name": "Bash", "session_id": "s-rec", "cwd": proj,
            "tool_input": {"command": "python3 make_plan.py"}});
        let out = deny_of(b, &root, &proj, "pre-bash", &bash);
        assert!(!out.contains("deny"), "{out}");
        eitri::fs::write(b, proj.join("docs/plans/made.md"), "# Plan\n").unwrap();
        let out = deny_of(b, &root, &proj, "post-bash", &bash);
        assert!(out.contains("made.md"), "{out}");
        assert!(out.contains("work op=plan_write"), "{out}");
        assert!(eitri::fs::is_file(b, proj.join("docs/plans/made.md")));

        // the user's grant opens the folder, to the hook and to `change`
        let a = call(
            &mut c,
            3,
            "graph/grants",
            json!({"grant": {"who": "any-outside", "what": "*", "access": "edit-records"}}),
        );
        assert!(a["error"].is_null(), "{a}");
        let out = deny_of(b, &root, &proj, "pre-edit", &write);
        assert!(!out.contains("records_write"), "{out}");
        let said = change(
            b,
            &mut bridge,
            13,
            "docs/plans/new.md",
            json!({"create": true, "new": "x\n"}),
        );
        assert!(
            eitri::fs::is_file(b, proj.join("docs/plans/new.md")),
            "{said}"
        );
        hub.end(b);
    })
    .unwrap();
}
