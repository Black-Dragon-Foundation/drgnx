//! The memory hooks' wiring: each hook event makes the hub call that the memory design names. A hub that records what
//! it was asked stands behind the hook, so a test fails when a call is not made. test-pattern: D (a fake hub).

use std::collections::BTreeMap;

use super::*;

/// A hub that answers from a table and keeps every call.
#[derive(Default)]
struct FakeHub {
    calls: Vec<(String, Value)>,
    answers: BTreeMap<String, Value>,
    /// The methods (`METHOD`) or keyed calls (`METHOD:KEY`) the hub fails with an error.
    failing: Vec<String>,
    /// The methods whose answer misses the caller's deadline.
    slow: Vec<String>,
}

impl FakeHub {
    /// METHOD (or `METHOD:KEY`) answers with an error.
    fn failing(mut self, method: &str) -> FakeHub {
        self.failing.push(method.to_owned());
        self
    }

    /// METHOD misses its deadline.
    fn late(mut self, method: &str) -> FakeHub {
        self.slow.push(method.to_owned());
        self
    }

    /// METHOD answers V; `METHOD:KEY` answers a call whose `key` (a setting) or `path` (a file) is KEY, before METHOD does.
    fn answering(mut self, method: &str, v: Value) -> FakeHub {
        self.answers.insert(method.to_owned(), v);
        self
    }

    /// The params of the calls of METHOD.
    fn of(&self, method: &str) -> Vec<&Value> {
        self.calls
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p)
            .collect()
    }
}

impl Calls for FakeHub {
    fn call(&mut self, method: &str, params: Value, _wait: Duration) -> villa::Result<Value> {
        let keyed = ["key", "path"]
            .iter()
            .find_map(|k| params[*k].as_str())
            .map(|k| format!("{method}:{k}"));
        self.calls.push((method.to_owned(), params));
        if self.slow.iter().any(|f| f == method) {
            return Err(villa::Error::timeout("the hub did not answer in time"));
        }
        if self
            .failing
            .iter()
            .any(|f| f == method || keyed.as_deref() == Some(f.as_str()))
        {
            return Err(villa::Error::invalid("the hub did not answer"));
        }
        Ok(keyed
            .and_then(|k| self.answers.get(&k))
            .or_else(|| self.answers.get(method))
            .cloned()
            .unwrap_or_else(|| json!({})))
    }
}

struct Sandbox {
    dir: tempfile::TempDir,
    env: Env,
}

fn sandbox(b: &saman::Blocking) -> Sandbox {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    eitri::fs::create_dir_all(b, &home).unwrap();
    let env = Env::new(
        &[
            (stig::HOME_VAR, home.to_str().unwrap()),
            (stig::Xdg::State.var(), state.to_str().unwrap()),
        ],
        1000,
    );
    Sandbox { dir, env }
}

fn run(
    b: &saman::Blocking,
    s: &Sandbox,
    hub: &mut FakeHub,
    event: HookEvent,
    input: Value,
) -> villa::Result<Done> {
    handle_with(b, hub, &s.env, event, "claude", s.dir.path(), &input)
}

/// A transcript of LINES lines at NAME in the sandbox.
fn transcript(b: &saman::Blocking, s: &Sandbox, name: &str, lines: &[&str]) -> String {
    let p = s.dir.path().join(name);
    eitri::fs::write(b, &p, format!("{}\n", lines.join("\n"))).unwrap();
    p.to_str().unwrap().to_owned()
}

/// The `Edit` of FILE in the sandbox, as the hook gets it.
fn edit_of(s: &Sandbox, file: &Path) -> Value {
    json!({"tool_name": "Edit", "session_id": "s1", "cwd": s.dir.path(),
           "tool_input": {"file_path": file, "old_string": "needle", "new_string": "haystack"}})
}

// [D] a fake hub
#[test]
fn an_edit_of_a_rust_file_is_refused_with_change_edit() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let mut hub = serving(&s, &code);
        let held = code.join("src/held.rs");
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &held)).unwrap();
        assert_eq!(d.rule, "deny-edit-file", "{:?}", d.fired);
        let out = d.out.unwrap();
        assert!(
            out.contains("op=edit") && out.contains("src/held.rs"),
            "{out}"
        );
        // a file that Hrafn does not hold: the edit is the agent's
        let local = code.join("src/local.rs");
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &local)).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None), "{:?}", d.fired);
        // relaxed: the edit goes on, and the rule that fired is named
        let mut hub = serving(&s, &code).answering(
            "settings/get:agents.hook-search",
            json!({"value": "relaxed"}),
        );
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &held)).unwrap();
        assert_eq!(d.out, None, "{:?}", d.fired);
        assert!(
            d.fired.iter().any(|f| f == "relaxed-deny-edit-file"),
            "{:?}",
            d.fired
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn an_edit_of_a_file_in_the_overlay_is_refused_with_commit_or_discard() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        // a memory file that is in the overlay: the overlay's refusal outranks the record write
        let file = s.dir.path().join("kb/memory/slot-queue.md");
        let mut hub = serving(&s, &code)
            .answering("records/mirror-kind", json!({"kind": "memory"}))
            .answering("tx/holds", json!({"held": true}));
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &file)).unwrap();
        assert_eq!(d.rule, "deny-overlay", "{:?}", d.fired);
        let out = d.out.unwrap();
        assert!(
            out.contains("tx op=commit") && out.contains("tx op=discard"),
            "{out}"
        );
        assert!(hub.of("memory/write").is_empty(), "{:?}", hub.calls);
        let asked = hub.of("tx/holds");
        assert_eq!(asked.len(), 1, "{:?}", hub.calls);
        assert_eq!(asked[0]["path"], file.to_str().unwrap());
        assert_eq!(asked[0]["kind"], "claude");
        assert!(
            asked[0]["pids"].as_array().is_some_and(|p| !p.is_empty()),
            "{asked:?}"
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn an_edit_of_a_memory_file_becomes_a_record_write() {
    saman::entry(|b| {
    let s = sandbox(b);
    let file = s.dir.path().join("kb/memory/slot-queue.md");
    let mut hub = FakeHub::default()
        .answering("records/mirror-kind", json!({"kind": "memory"}))
        .answering(
            "memory/write",
            json!({"saved": "saved as memory slot-queue"}),
        );
    let input = json!({
        "tool_name": "Write", "session_id": "s1", "cwd": s.dir.path(),
        "tool_input": {"file_path": file, "content": "---\nname: slot-queue\n---\nThe queue holds runs.\n"},
    });
    let d = run(b, &s, &mut hub, HookEvent::PreEdit, input).unwrap();
    assert_eq!(d.rule, "route-memory");
    assert!(d.out.unwrap().contains("saved as memory slot-queue"));
    assert_eq!(hub.of("records/mirror-kind").len(), 1);
    let w = hub.of("memory/write");
    assert_eq!(w.len(), 1, "{:?}", hub.calls);
    assert_eq!(w[0]["op"], "hook-write");
    assert_eq!(w[0]["path"], file.to_str().unwrap());
    assert_eq!(w[0]["agent"], "claude:s1");
    assert!(
        w[0]["content"]
            .as_str()
            .unwrap()
            .contains("The queue holds runs.")
    );
}).unwrap();
}

// [D] a fake hub
#[test]
fn a_write_into_a_folder_of_records_is_refused_as_the_hub_says() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let plan = code.join("docs/plans/x.md");
        let refusing = || {
            serving(&s, &code).answering(
                "records/write-refusal",
                json!({"why": "Use `work op=plan_write`."}),
            )
        };
        let bash = |command: &str| {
            json!({"tool_name": "Bash", "session_id": "s1", "cwd": code,
                   "tool_input": {"command": command}})
        };
        let mut hub = refusing();
        for (event, input) in [
            (HookEvent::PreEdit, edit_of(&s, &plan)),
            (HookEvent::PreBash, bash("echo x > docs/plans/x.md")),
            (HookEvent::PreBash, bash("echo x | tee docs/plans/x.md")),
        ] {
            let d = run(b, &s, &mut hub, event, input).unwrap();
            assert_eq!(d.rule, "deny-records", "{:?}", d.fired);
            assert!(d.out.unwrap().contains("work op=plan_write"));
        }
        let asked = hub.of("records/write-refusal");
        assert_eq!(asked.len(), 3, "{:?}", hub.calls);
        assert_eq!(asked[1]["path"], plan.to_str().unwrap());
        assert!(
            asked[0]["actors"]
                .as_array()
                .is_some_and(|a| a.contains(&json!("s1"))),
            "{asked:?}"
        );
        // no md file is not asked about; a hub that fails the question refuses nothing
        let mut hub = refusing();
        let source = edit_of(&s, &code.join("src/local.rs"));
        run(b, &s, &mut hub, HookEvent::PreEdit, source).unwrap();
        run(
            b,
            &s,
            &mut hub,
            HookEvent::PreBash,
            bash("echo x > src/local.rs"),
        )
        .unwrap();
        assert!(
            hub.of("records/write-refusal").is_empty(),
            "{:?}",
            hub.calls
        );
        let mut hub = serving(&s, &code).failing("records/write-refusal");
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &plan)).unwrap();
        assert_ne!(d.rule, "deny-records");
    })
    .unwrap();
}

/// A hub that serves the repository `code` inside the sandbox's project, with the settings the search rules read, and
/// that says Hrafn holds `src/held.rs` and not `src/local.rs` (git ignores it).
fn serving(_s: &Sandbox, code: &Path) -> FakeHub {
    FakeHub::default()
        .answering("search/list", json!({"roots": [{"root": code}]}))
        .answering("settings/get:agents.hook-exempt", json!({"value": []}))
        .answering("settings/get:agents.hook-search", json!({"value": "enforce"}))
        .answering("settings/get:agents.local-builds", json!({"value": "allow"}))
        .answering("settings/get:agents.check-command", json!({"value": ""}))
        .answering("settings/get:agents.remote-commands", json!({"value": []}))
        .answering(
            "search/why:src/held.rs",
            json!({"verdict": "index", "layer": "builtin", "list": "default"}),
        )
        .answering(
            "search/why:src/local.rs",
            json!({"verdict": "ignored", "layer": "builtin", "list": "default", "rule": "git does not list it"}),
        )
        .answering("agents/can-answer", json!({"answers": true}))
}

/// A real repository `records` in the sandbox whose `docs/plans` holds one committed file, and a hub whose setting
/// names that folder and that refuses every write there.
fn records_of(b: &saman::Blocking, s: &Sandbox) -> (PathBuf, FakeHub) {
    let top = s.dir.path().join("records");
    eitri::fs::create_dir_all(b, top.join("docs/plans")).unwrap();
    eitri::fs::write(b, top.join("docs/plans/old.md"), "# Old\n").unwrap();
    in_git(b, &top, &["init", "-q"]);
    in_git(b, &top, &["add", "-A"]);
    in_git(b, &top, &["commit", "-q", "-m", "one"]);
    let hub = serving(s, &top)
        .answering("settings/get:agents.hook-generators", json!({"value": []}))
        .answering(
            "settings/get:agents.hook-stop-decisions",
            json!({"value": []}),
        )
        .answering(
            "settings/get:agents.record-folders",
            json!({"value": ["docs/plans"]}),
        )
        .answering(
            "records/write-refusal",
            json!({"why": "Use `work op=plan_write`."}),
        );
    (top, hub)
}

/// git in DIR; a commit is dated long ago, so that no command of the test made it.
fn in_git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    git_dated(b, dir, Some("2000-01-01T00:00:00"), args);
}

fn git_dated(b: &saman::Blocking, dir: &Path, committed: Option<&str>, args: &[&str]) {
    let mut git = stofn::proc::Command::new("git");
    git.arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args);
    if let Some(date) = committed {
        git.env("GIT_COMMITTER_DATE", date);
    }
    assert!(git.status(b).unwrap().success(), "git {args:?}");
}

/// One shell call of the session in TOP: the hook before it, DOES, and the hook after it. What the second one says.
fn shell_call(
    b: &saman::Blocking,
    s: &Sandbox,
    hub: &mut FakeHub,
    top: &Path,
    background: bool,
    does: impl FnOnce(),
) -> String {
    let input = json!({"tool_name": "Bash", "session_id": "s1", "cwd": top,
        "tool_input": {"command": "python3 make.py", "run_in_background": background}});
    run(b, s, hub, HookEvent::PreBash, input.clone()).unwrap();
    does();
    let d = run(b, s, hub, HookEvent::PostBash, input).unwrap();
    d.out.unwrap_or_default()
}

fn at_stop(b: &saman::Blocking, s: &Sandbox, hub: &mut FakeHub, top: &Path) -> String {
    let input = json!({"session_id": "s1", "cwd": top, "stop_hook_active": false});
    let d = run(b, s, hub, HookEvent::Stop, input).unwrap();
    d.out.unwrap_or_default()
}

// [D] a fake hub
#[test]
fn a_file_that_any_program_left_in_a_record_folder_is_told_after_the_command() {
    saman::entry(|b| {
        let s = sandbox(b);
        let (top, mut hub) = records_of(b, &s);
        let put = |name: &str, text: &str| {
            eitri::fs::write(b, top.join("docs/plans").join(name), text).unwrap();
        };
        let out = shell_call(b, &s, &mut hub, &top, false, || put("new.md", "x\n"));
        assert!(out.contains("\"decision\":\"block\""), "{out}");
        assert!(out.contains("work op=plan_write"), "{out}");
        assert!(eitri::fs::is_file(b, top.join("docs/plans/new.md")));
        // the stop tells it once more while it is there, and then no more
        let out = at_stop(b, &s, &mut hub, &top);
        assert!(out.contains("work op=plan_write"), "{out}");
        assert_eq!(at_stop(b, &s, &mut hub, &top), "");
        // a committed file that the command changed, and one that it wrote and committed at once
        let out = shell_call(b, &s, &mut hub, &top, false, || {
            put("old.md", "# Changed\n")
        });
        assert!(out.contains("block"), "{out}");
        let out = shell_call(b, &s, &mut hub, &top, false, || {
            put("kept.md", "x\n");
            in_git(b, &top, &["add", "-A"]);
            git_dated(b, &top, None, &["commit", "-q", "-m", "two"]);
        });
        assert!(out.contains("block"), "{out}");
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_users_editor_the_hubs_copies_and_git_give_no_notice() {
    saman::entry(|b| {
        let s = sandbox(b);
        let (top, hub) = records_of(b, &s);
        let mirror = top.join("docs/plans/mirror.md");
        let mut hub = hub.answering(
            "records/mirrors",
            json!({"mirrors": [{"path": mirror, "state": "clean"}]}),
        );
        let put = |name: &str| {
            eitri::fs::write(b, top.join("docs/plans").join(name), "x\n").unwrap();
        };
        assert_eq!(shell_call(b, &s, &mut hub, &top, false, || ()), "");
        // the user's editor, between two commands
        put("by-hand.md");
        assert_eq!(shell_call(b, &s, &mut hub, &top, false, || ()), "");
        assert_eq!(at_stop(b, &s, &mut hub, &top), "");
        // a copy that the hub writes
        let out = shell_call(b, &s, &mut hub, &top, false, || put("mirror.md"));
        assert_eq!(out, "");
        // a checkout that brings a file
        in_git(b, &top, &["add", "-A"]);
        in_git(b, &top, &["commit", "-q", "-m", "two"]);
        in_git(b, &top, &["rm", "-q", "docs/plans/old.md"]);
        in_git(b, &top, &["commit", "-q", "-m", "three"]);
        let out = shell_call(b, &s, &mut hub, &top, false, || {
            in_git(b, &top, &["checkout", "-q", "HEAD~1"]);
        });
        assert_eq!(out, "");
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_file_that_a_background_command_writes_late_is_told_at_the_stop() {
    saman::entry(|b| {
        let s = sandbox(b);
        let (top, mut hub) = records_of(b, &s);
        assert_eq!(shell_call(b, &s, &mut hub, &top, true, || ()), "");
        eitri::fs::write(b, top.join("docs/plans/late.md"), "x\n").unwrap();
        let out = at_stop(b, &s, &mut hub, &top);
        assert!(out.contains("work op=plan_write"), "{out}");
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_copy_or_a_move_into_a_record_folder_is_refused_before_it_runs() {
    saman::entry(|b| {
        let s = sandbox(b);
        let (top, mut hub) = records_of(b, &s);
        for command in [
            "cp x.md docs/plans/y.md",
            "mv x.md docs/plans/",
            "cd docs && install -m 644 ../x.md plans",
            "ln -t docs/plans x.md",
            "dd if=x of=docs/plans/z.md",
        ] {
            let input = json!({"tool_name": "Bash", "session_id": "s1", "cwd": top,
                "tool_input": {"command": command}});
            let d = run(b, &s, &mut hub, HookEvent::PreBash, input).unwrap();
            assert_eq!(d.rule, "deny-records", "{command}");
        }
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_plan_written_as_a_file_gets_a_hint_and_an_empty_setting_is_named() {
    saman::entry(|b| {
        let s = sandbox(b);
        let (top, mut hub) = records_of(b, &s);
        let mut write = |content: &str| {
            let input = json!({"tool_name": "Write", "session_id": "s1", "cwd": top,
                "tool_input": {"file_path": s.dir.path().join("notes.md"), "content": content}});
            let d = handle_with(
                b,
                &mut hub,
                &s.env,
                HookEvent::PostEdit,
                "claude",
                &top,
                &input,
            );
            d.unwrap().out.unwrap_or_default()
        };
        assert!(write("# X\n\n### Task 1: do\n").contains("work op=plan_write"));
        assert!(write("- [ ] a\n- [ ] b\n- [ ] c\n").contains("work op=plan_write"));
        assert_eq!(write("# Notes\n\n- one\n"), "");
        let note = strays::unguarded(b, &top).unwrap();
        assert!(
            note.contains("agents.record-folders") && note.contains("docs/plans"),
            "{note}"
        );
        assert_eq!(strays::unguarded(b, s.dir.path()), None);
    })
    .unwrap();
}

/// The sandbox's repository with its two files.
fn repository(b: &saman::Blocking, s: &Sandbox) -> PathBuf {
    let code = s.dir.path().join("code");
    for f in ["src/held.rs", "src/local.rs"] {
        let p = code.join(f);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, p, "fn needle() {}\n").unwrap();
    }
    code
}

// [D] a fake hub
#[test]
fn the_native_grep_asks_hrafn_before_it_refuses_and_a_glob_asks_nothing() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let grep = |file: &str, mode: &str| {
            json!({"tool_name": "Grep", "session_id": "s1", "cwd": s.dir.path(),
                   "tool_input": {"pattern": "needle", "path": code.join(file), "output_mode": mode}})
        };
        // a file Hrafn holds: refused, after one question about it (the path is relative to its repository)
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("src/held.rs", "content")).unwrap();
        assert_eq!(d.rule, "deny-name", "{:?}", d.fired);
        assert!(d.out.is_some());
        let why = hub.of("search/why");
        assert_eq!(why.len(), 1, "{:?}", hub.calls);
        assert_eq!(why[0]["path"], "src/held.rs");
        assert_eq!(why[0]["root"], code.to_str().unwrap());
        // the cheap questions: from the open index, and no count of any store
        assert_eq!(why[0]["held"], true, "{:?}", hub.calls);
        let listed = hub.of("search/list");
        assert_eq!(listed.len(), 1, "{:?}", hub.calls);
        assert_eq!(listed[0]["counts"], false);
        // a file it does not hold: allowed, with the same one question
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("src/local.rs", "content")).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None));
        assert_eq!(hub.of("search/why").len(), 1);
        // a folder is held (the index serves the tree): no question
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("src", "content")).unwrap();
        assert_eq!(d.rule, "deny-name");
        assert!(hub.of("search/why").is_empty(), "{:?}", hub.calls);
        // a folder that git ignores has no file in the list: allowed
        eitri::fs::create_dir_all(b, code.join("out")).unwrap();
        let mut hub = serving(&s, &code).answering("search/files", json!({"files": ["src/held.rs"]}));
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("out", "files_with_matches")).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None));
        // a list of files is one call of the code search too
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("src/held.rs", "files_with_matches")).unwrap();
        assert_eq!(d.rule, "deny-name", "{:?}", d.fired);
        // a Glob is allowed with no question at all
        let mut hub = serving(&s, &code);
        let glob = json!({"tool_name": "Glob", "cwd": s.dir.path(),
                          "tool_input": {"pattern": "**/*.rs", "path": code}});
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, glob).unwrap();
        assert_eq!(d.rule, "allow-glob");
        assert!(hub.of("search/why").is_empty(), "{:?}", hub.calls);
        // a hub that cannot say whether it holds the file does not make the refusal go away
        let mut hub = serving(&s, &code).answering("search/why:src/held.rs", json!({"nonsense": 1}));
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep("src/held.rs", "content")).unwrap();
        assert_eq!(d.rule, "deny-name");
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_search_rule_allows_when_hrafn_cannot_be_asked() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let mut hub = serving(&s, &code).failing("search/why");
        let grep = json!({"tool_name": "Grep", "session_id": "s1", "cwd": s.dir.path(),
            "tool_input": {"pattern": "needle", "path": code.join("src/held.rs"), "output_mode": "content"}});
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None), "{:?}", d.fired);
        let mut hub = serving(&s, &code).failing("search/why");
        let cmd = format!("grep -n needle {}", code.join("src/held.rs").display());
        let bash = json!({"tool_name": "Bash", "session_id": "s1", "cwd": s.dir.path(), "tool_input": {"command": cmd}});
        let d = run(b, &s, &mut hub, HookEvent::PreBash, bash).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None), "{:?}", d.fired);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_native_read_asks_hrafn_before_it_is_refused_with_the_code_read_call() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let read = |file: &str| {
            json!({"tool_name": "Read", "session_id": "s1", "cwd": s.dir.path(),
                   "tool_input": {"file_path": code.join(file), "offset": 10, "limit": 5}})
        };
        // a file Hrafn holds: refused with the same lines, after one question about it
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, read("src/held.rs")).unwrap();
        assert_eq!(d.rule, "deny-read-file", "{:?}", d.fired);
        let out = d.out.unwrap();
        assert!(
            out.contains("op=read") && out.contains("10-14") && out.contains("src/held.rs"),
            "{out}"
        );
        assert_eq!(hub.of("search/why").len(), 1, "{:?}", hub.calls);
        // a file it does not hold: allowed
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, read("src/local.rs")).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None));
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn with_no_hub_a_fallback_rule_allows_and_logs_why() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let read = json!({"tool_name": "Read", "session_id": "s1", "cwd": s.dir.path(),
            "tool_input": {"file_path": code.join("src/held.rs")}});
        // the hub that cannot say which roots it serves: the hook has no verdict, so it fails the call (the hook's
        // main turns that into `allow-error` with the error in the log line), never a refusal
        let mut hub = serving(&s, &code).failing("search/list");
        match run(b, &s, &mut hub, HookEvent::PreGrep, read.clone()) {
            Ok(d) => panic!("a verdict with no hub: {:?}", d.rule),
            Err(e) => assert!(!e.to_string().is_empty()),
        }
        // the hub that answers but cannot say whether it holds the file: allowed (the existing rule for a search)
        let mut hub = serving(&s, &code).failing("search/why");
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, read).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None), "{:?}", d.fired);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn every_refusal_names_only_the_one_server_and_its_tool() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let mut hub = serving(&s, &code);
        let grep = json!({"tool_name": "Grep", "session_id": "s1", "cwd": s.dir.path(),
            "tool_input": {"pattern": "needle", "path": code.join("src/held.rs"), "output_mode": "content"}});
        let d = run(b, &s, &mut hub, HookEvent::PreGrep, grep).unwrap();
        let out = d.out.unwrap();
        assert!(out.contains("mcp__drgnx__code"), "{out}");
        assert!(!out.contains("drgnx-code") && !out.contains("drgnx-search"), "{out}");
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_shell_grep_asks_hrafn_before_it_refuses_too() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let bash = |cmd: String| {
            json!({"tool_name": "Bash", "session_id": "s1", "cwd": s.dir.path(), "tool_input": {"command": cmd}})
        };
        let mut hub = serving(&s, &code);
        let held = bash(format!("grep -n needle {}", code.join("src/held.rs").display()));
        let d = run(b, &s, &mut hub, HookEvent::PreBash, held).unwrap();
        assert_eq!(d.rule, "deny-name");
        let mut hub = serving(&s, &code);
        let local = bash(format!("grep -n needle {}", code.join("src/local.rs").display()));
        let d = run(b, &s, &mut hub, HookEvent::PreBash, local).unwrap();
        assert_eq!((d.rule.as_str(), d.out), ("allow", None));
        assert_eq!(hub.of("search/why").len(), 1, "{:?}", hub.calls);
        // a command that is not a search asks nothing
        let mut hub = serving(&s, &code);
        let d = run(b, &s, &mut hub, HookEvent::PreBash, bash("ls".into())).unwrap();
        assert_eq!(d.rule, "allow");
        assert!(hub.of("search/why").is_empty());
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_pre_grep_event_has_its_word_and_is_in_the_list() {
    assert_eq!(HookEvent::PreGrep.word(), "pre-grep");
    assert_eq!(HookEvent::parse("pre-grep"), Some(HookEvent::PreGrep));
    assert!(HookEvent::ALL.contains(&HookEvent::PreGrep));
}

/// The user's Claude file holds drgnx's MCP server, as the setup writes it.
fn configure_drgnx(b: &saman::Blocking, s: &Sandbox) {
    let p = s.dir.path().join("home/.claude.json");
    eitri::fs::write(
        b,
        p,
        r#"{"mcpServers": {"drgnx": {"command": "drgnx", "args": ["mcp-bridge"]}}}"#,
    )
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_session_start_hook_names_the_work_tool_only_for_an_agent_that_has_the_server() {
    saman::entry(|b| {
        let s = sandbox(b);
        let input = json!({"session_id": "s1", "cwd": s.dir.path()});
        let mut hub = FakeHub::default().answering("memory/read", json!({"text": "INDEX"}));
        let d = run(b, &s, &mut hub, HookEvent::SessionStart, input.clone()).unwrap();
        let out: Value = serde_json::from_str(&d.out.unwrap()).unwrap();
        let text = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(!text.contains("work op=next"), "{text}");
        // no server and no brief: nothing is injected
        let mut none = FakeHub::default();
        let d = run(b, &s, &mut none, HookEvent::SessionStart, input).unwrap();
        assert_eq!(d.out, None);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_session_start_hook_injects_the_bootstrap_and_the_index() {
    saman::entry(|b| {
        let s = sandbox(b);
        configure_drgnx(b, &s);
        let mut hub =
            FakeHub::default().answering("memory/read", json!({"text": "INDEX: slot-queue"}));
        let input = json!({"session_id": "s1", "cwd": s.dir.path()});
        let d = run(b, &s, &mut hub, HookEvent::SessionStart, input.clone()).unwrap();
        let out: Value = serde_json::from_str(&d.out.unwrap()).unwrap();
        let text = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(text.starts_with(events::BOOTSTRAP), "{text}");
        assert!(
            text.contains("work op=next") && text.contains("drgnx-review"),
            "{text}"
        );
        assert!(text.ends_with("INDEX: slot-queue"), "{text}");
        // no index: the bootstrap goes in alone
        let mut none = FakeHub::default();
        let d = run(b, &s, &mut none, HookEvent::SessionStart, input).unwrap();
        let out: Value = serde_json::from_str(&d.out.unwrap()).unwrap();
        assert_eq!(
            out["hookSpecificOutput"]["additionalContext"],
            events::BOOTSTRAP
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn the_stop_hook_asks_what_was_decided_and_remembers_it_asked() {
    saman::entry(|b| {
        let s = sandbox(b);
        let t = transcript(
            b,
            &s,
            "t.jsonl",
            &[r#"{"type":"user","message":{"content":"we decide on the slot queue"}}"#],
        );
        let mut hub = FakeHub::default().answering("settings/get", json!({"value": ["main"]}));
        let input = json!({"session_id": "s1", "transcript_path": t, "cwd": s.dir.path()});
        let d = run(b, &s, &mut hub, HookEvent::Stop, input.clone()).unwrap();
        assert_eq!(d.rule, "stop-asked");
        assert!(d.out.unwrap().contains("work op=decide"));
        assert_eq!(
            hub.of("settings/get")[0]["key"],
            "agents.hook-stop-decisions"
        );
        // the same transcript again: the ask was made once
        let again = run(b, &s, &mut hub, HookEvent::Stop, input).unwrap();
        assert!(again.out.is_none(), "{:?}", again.fired);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_compaction_tells_the_hub_where_the_session_was() {
    saman::entry(|b| {
        let s = sandbox(b);
        let t = transcript(b, &s, "c.jsonl", &["{}", "{}", "{}"]);
        let mut hub = FakeHub::default();
        let input = json!({"session_id": "s1", "transcript_path": t, "cwd": s.dir.path()});
        let d = run(b, &s, &mut hub, HookEvent::PreCompact, input).unwrap();
        assert_eq!(d.rule, "boundary-recorded");
        let w = hub.of("memory/write");
        assert_eq!(w.len(), 1, "{:?}", hub.calls);
        assert_eq!(
            (w[0]["op"].as_str(), w[0]["session"].as_str()),
            (Some("boundary"), Some("s1"))
        );
        assert_eq!(w[0]["entry"], 3);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_session_start_gets_the_brief_and_a_prompt_gets_a_recall() {
    saman::entry(|b| {
        let s = sandbox(b);
        let mut hub = FakeHub::default()
            .answering("memory/read", json!({"text": "the brief of the session"}));
        let d = run(
            b,
            &s,
            &mut hub,
            HookEvent::SessionStart,
            json!({"session_id": "s1", "cwd": s.dir.path()}),
        )
        .unwrap();
        assert_eq!(d.rule, "session-brief");
        assert!(d.out.unwrap().contains("the brief of the session"));
        assert_eq!(hub.of("memory/read")[0]["op"], "brief");
        // a prompt asks the hub to recall; its hits reach the turn
        let mut hub = FakeHub::default().answering(
        "memory/read",
        json!({"rows": [{"hits": [{"line": "the slot queue holds runs", "authority": "fact"}]}]}),
    );
        let d = run(b,
        &s,
        &mut hub,
        HookEvent::Prompt,
        json!({"session_id": "s1", "cwd": s.dir.path(), "prompt": "how does the slot queue work?"}),
    )
    .unwrap();
        assert_eq!(d.rule, "prompt-recall");
        assert!(d.out.unwrap().contains("the slot queue holds runs"));
        let q = hub.of("memory/read");
        assert_eq!(
            (q[0]["op"].as_str(), q[0]["k"].as_u64()),
            (Some("recall"), Some(3))
        );
        assert_eq!(q[0]["query"], "how does the slot queue work?");
    })
    .unwrap();
}

// [D] files in a temp dir: the setup writes the install's stable path, never the path of the version that runs it
// (`ratatoskr update` deletes old versions), and `--check` calls an entry with a version's path out of date.
#[test]
fn setup_writes_the_stable_path_and_check_calls_a_versioned_one_out_of_date() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        eitri::fs::create_dir_all(b, &home).unwrap();
        let env = Env::new(
            &[
                (stig::HOME_VAR, home.to_str().unwrap()),
                ("DRGNX_DATA_DIR", data.to_str().unwrap()),
            ],
            1000,
        );
        let stable = crate::update::links::layout_of(&env).stable();
        let versioned = data.join("versions/abc-1/bin/drgnx");
        let servers = home.join(".claude.json");
        let old = json!({"mcpServers": {"drgnx": {"command": versioned,
            "args": ["mcp-bridge", "--outside", "--kind", "claude"]}}});
        eitri::fs::write(b, &servers, old.to_string()).unwrap();
        let check = SetupOpts {
            check: true,
            ..SetupOpts::default()
        };
        let write = SetupOpts {
            yes: true,
            ..SetupOpts::default()
        };
        assert_eq!(
            run_setup(b, &env, Kind::Claude, None, check),
            1,
            "an entry with a version's path is out of date"
        );
        assert_eq!(run_setup(b, &env, Kind::Claude, None, write), 0);
        let written: Value =
            serde_json::from_str(&eitri::fs::read_to_string(b, &servers).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["drgnx"]["command"], json!(stable));
        let settings = eitri::fs::read_to_string(b, home.join(".claude/settings.json")).unwrap();
        let versions = data.join("versions").display().to_string();
        assert!(!settings.contains(&versions), "{settings}");
        assert!(
            settings.contains(&format!("{} agents hook", stable.display())),
            "{settings}"
        );
        assert_eq!(
            run_setup(b, &env, Kind::Claude, None, check),
            0,
            "the written kit is current"
        );
    })
    .unwrap();
}

// [D] files in a temp dir: `agents setup --tier T` writes tier T on the entry (a new one, or over the user's own), a
// run without the flag keeps it, and `--check --tier T` calls an entry with another tier out of date.
#[test]
fn the_tier_flag_writes_the_tier_and_a_run_without_it_keeps_it() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        eitri::fs::create_dir_all(b, &home).unwrap();
        let env = Env::new(
            &[
                (stig::HOME_VAR, home.to_str().unwrap()),
                ("DRGNX_DATA_DIR", dir.path().join("data").to_str().unwrap()),
            ],
            1000,
        );
        let servers = home.join(".claude.json");
        let args = || -> Value {
            let v: Value =
                serde_json::from_str(&eitri::fs::read_to_string(b, &servers).unwrap()).unwrap();
            v["mcpServers"]["drgnx"]["args"].clone()
        };
        let with = |tier: Option<ToolTier>, check: bool| SetupOpts {
            check,
            yes: true,
            tier,
            ..SetupOpts::default()
        };
        let base = ["mcp-bridge", "--outside", "--kind", "claude"];
        assert_eq!(
            run_setup(
                b,
                &env,
                Kind::Claude,
                None,
                with(Some(ToolTier::Full), false)
            ),
            0
        );
        assert_eq!(
            args(),
            json!([base[0], base[1], base[2], base[3], "--tier", "full"])
        );
        // no flag: the tier on the entry stays, and the kit is current
        assert_eq!(run_setup(b, &env, Kind::Claude, None, with(None, true)), 0);
        assert_eq!(run_setup(b, &env, Kind::Claude, None, with(None, false)), 0);
        assert_eq!(
            args(),
            json!([base[0], base[1], base[2], base[3], "--tier", "full"])
        );
        // the flag over the user's tier
        assert_eq!(
            run_setup(
                b,
                &env,
                Kind::Claude,
                None,
                with(Some(ToolTier::Core), true)
            ),
            1,
            "another tier is out of date"
        );
        assert_eq!(
            run_setup(
                b,
                &env,
                Kind::Claude,
                None,
                with(Some(ToolTier::Core), false)
            ),
            0
        );
        assert_eq!(
            args(),
            json!([base[0], base[1], base[2], base[3], "--tier", "core"])
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_refusal_that_names_a_call_waits_for_the_hubs_word_that_the_call_answers() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let held = code.join("src/held.rs");
        let grep = json!({"tool_name": "Bash", "session_id": "s1", "cwd": code,
                          "tool_input": {"command": "grep -rn 'fn needle' src/held.rs"}});
        let read = json!({"tool_name": "Read", "session_id": "s1", "cwd": code,
                          "tool_input": {"file_path": held}});
        let asks = [
            (HookEvent::PreBash, grep, "symbols"),
            (HookEvent::PreGrep, read, "read"),
            (HookEvent::PreEdit, edit_of(&s, &held), "edit"),
        ];
        for (event, input, op) in asks {
            let no = json!({"answers": false, "reason": "no grammar"});
            for mut hub in [
                serving(&s, &code).answering("agents/can-answer", no),
                serving(&s, &code).failing("agents/can-answer"),
            ] {
                let d = run(b, &s, &mut hub, event, input.clone()).unwrap();
                assert_eq!(d.out, None, "{op}: {:?}", d.fired);
                assert!(d.fired.iter().any(|f| f == "unanswerable"), "{:?}", d.fired);
                let asked = hub.of("agents/can-answer");
                assert_eq!(asked.len(), 1, "{:?}", hub.calls);
                assert_eq!(asked[0]["op"], op);
                assert_eq!(asked[0]["kind"], "claude");
                assert_eq!(asked[0]["paths"], json!([held]), "{op}");
            }
        }
        // a command that is not refused asks nothing
        let mut hub = serving(&s, &code);
        let ls = json!({"tool_name": "Bash", "session_id": "s1", "cwd": code,
                        "tool_input": {"command": "ls"}});
        run(b, &s, &mut hub, HookEvent::PreBash, ls).unwrap();
        assert!(hub.of("agents/can-answer").is_empty(), "{:?}", hub.calls);
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_hub_that_answers_late_is_asked_again_only_when_its_answer_is_ready() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let held = code.join("src/held.rs");
        let state = runstav::paths::state_dir(&s.env);
        let mut slow = serving(&s, &code).late("agents/can-answer");
        let mut hub = serving(&s, &code);
        let edit =
            |hub: &mut FakeHub| run(b, &s, hub, HookEvent::PreEdit, edit_of(&s, &held)).unwrap();
        let d = edit(&mut slow);
        assert_eq!(
            (d.rule.as_str(), &d.out),
            ("allow-late", &None),
            "{:?}",
            d.fired
        );
        assert!(d.fired.iter().any(|f| f == "late"), "{:?}", d.fired);
        // the hub still owes the answer: nothing is asked, and the call is allowed
        let d = edit(&mut hub);
        assert_eq!(
            (d.rule.as_str(), &d.out),
            ("allow-late", &None),
            "{:?}",
            d.fired
        );
        assert!(hub.of("agents/can-answer").is_empty(), "{:?}", hub.calls);
        // the answer is ready: the next call asks, and is refused
        late::answered(b, &state, "s1").unwrap();
        assert_eq!(edit(&mut hub).rule, "deny-edit-file");
        // a fresh start of the session owes nothing
        edit(&mut slow);
        let start = json!({"session_id": "s1", "cwd": code, "source": "startup"});
        run(
            b,
            &s,
            &mut serving(&s, &code),
            HookEvent::SessionStart,
            start,
        )
        .unwrap();
        assert_eq!(edit(&mut hub).rule, "deny-edit-file");
        // an answer that is ready before the hook gives up leaves no mark
        late::asking(b, &state, "s1").unwrap();
        late::answered(b, &state, "s1").unwrap();
        late::missed(b, &state, "s1").unwrap();
        assert!(!late::is_late(b, &state, "s1"));
        // the log counts the calls that a late hub let through
        let line = r#"{"ts_ms":1,"rule":"allow-late","kind":"claude"}"#;
        let stats = log::stats(line, None);
        assert_eq!((stats.late, stats.refused), (1, 0));
        assert!(log::render(&stats).contains("1 allowed because the hub answered late"));
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_record_write_that_the_hub_is_late_with_is_not_written_to_the_file() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let memory = code.join("kb/memory/x.md");
        let mut hub = serving(&s, &code)
            .answering("records/mirror-kind", json!({"kind": "memory"}))
            .late("memory/write");
        let write = json!({"tool_name": "Write", "session_id": "s1", "cwd": code,
                           "tool_input": {"file_path": memory, "content": "x"}});
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, write).unwrap();
        assert_eq!(d.rule, "deny-memory-late", "{:?}", d.fired);
        assert!(d.out.unwrap().contains("Send the same write again"));
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn an_edit_while_the_list_of_mirrors_is_late_is_refused_once() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let doc = code.join("docs/plan.md");
        let mut slow = serving(&s, &code).late("records/mirrors");
        let edit = |hub: &mut FakeHub, file: &Path| {
            run(b, &s, hub, HookEvent::PreEdit, edit_of(&s, file)).unwrap()
        };
        let d = edit(&mut slow, &doc);
        assert_eq!(d.rule, "deny-mirror-late", "{:?}", d.fired);
        assert!(d.out.unwrap().contains("Try again"));
        let d = edit(&mut slow, &doc);
        assert_eq!((d.rule.as_str(), d.out), ("allow-late", None));
        // an answer in time: the next late one is refused again
        edit(&mut serving(&s, &code), &doc);
        assert_eq!(edit(&mut slow, &doc).rule, "deny-mirror-late");
        // no mirror is a source file, or a file outside the served projects
        edit(&mut serving(&s, &code), &doc);
        assert_eq!(
            edit(&mut slow, &code.join("src/local.rs")).rule,
            "allow-late"
        );
        assert_eq!(
            edit(&mut slow, &s.dir.path().join("note.md")).rule,
            "allow-late"
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn a_refusal_names_a_path_from_the_root_of_the_agents_project() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let doc = code.join("src/notes.md");
        let mut hub = serving(&s, &code);
        let grep = json!({"tool_name": "Bash", "session_id": "s1", "cwd": code.join("src"),
                          "tool_input": {"command": format!("grep -n '^#' {}", doc.display())}});
        let d = run(b, &s, &mut hub, HookEvent::PreBash, grep).unwrap();
        assert_eq!(d.rule, "deny-headings", "{:?}", d.fired);
        let out: Value = serde_json::from_str(&d.out.unwrap()).unwrap();
        let reason = out["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(reason.contains(r#"{"path":"src/notes.md""#), "{reason}");
        // a shell that moved to a subfolder leaves the project where the agent's CLI says it is
        let sub = code.join("src").display().to_string();
        let mut env = s.env.clone();
        assert_eq!(project_of(&env, "claude", &sub), code.join("src"));
        env.vars
            .insert("CLAUDE_PROJECT_DIR".into(), code.display().to_string());
        assert_eq!(project_of(&env, "claude", &sub), code);
        assert_eq!(project_of(&env, "opencode", &sub), code.join("src"));
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn an_edit_refusal_names_the_worktree_and_the_path_that_the_hub_gave() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let mut hub = serving(&s, &code).answering(
            "agents/can-answer",
            json!({"answers": true, "worktree": "/w/tree", "paths": ["sub/held.rs"]}),
        );
        let held = code.join("src/held.rs");
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &held)).unwrap();
        let out = d.out.unwrap();
        assert!(
            out.contains(r#"\"worktree\":\"/w/tree\""#) && out.contains(r#"\"sub/held.rs\""#),
            "{out}"
        );
    })
    .unwrap();
}

// [D] a fake hub
#[test]
fn an_edit_in_a_worktree_is_refused_with_the_worktree_to_pass() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let held = code.join("src/held.rs");
        let worktree = code.to_str().unwrap().to_owned();
        let mut hub = serving(&s, &code).answering(
            "agents/can-answer",
            json!({"answers": true, "worktree": worktree, "paths": ["src/held.rs"]}),
        );
        let d = run(b, &s, &mut hub, HookEvent::PreEdit, edit_of(&s, &held)).unwrap();
        assert_eq!(d.rule, "deny-edit-file", "{:?}", d.fired);
        let out = d.out.unwrap();
        assert!(
            out.contains("op=edit") && out.contains(&worktree) && out.contains("src/held.rs"),
            "{out}"
        );
    })
    .unwrap();
}

/// A shell write of a project file is refused with the words of the call that will answer for that file and its state:
/// `change`; the agent's own tools when the edit hook lets them write; `tx` for a file of the overlay.
// [D] a fake hub
#[test]
fn a_shell_write_is_refused_with_the_call_that_the_edit_hook_allows() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let held = code.join("src/held.rs");
        let held = held.display();
        let writes = [
            (
                "deny-heredoc",
                format!("cat >> {held} <<EOF\nfn x() {{}}\nEOF"),
            ),
            ("deny-edit", format!("sed -i s/needle/x/ {held}")),
        ];
        let refused = |hub: &mut FakeHub, cmd: &str| {
            let input = json!({"tool_name": "Bash", "session_id": "s1", "cwd": s.dir.path(),
                               "tool_input": {"command": cmd}});
            let d = run(b, &s, hub, HookEvent::PreBash, input).unwrap();
            (d.rule, d.out.unwrap_or_default())
        };
        for (rule, cmd) in &writes {
            let (got, out) = refused(&mut serving(&s, &code), cmd);
            assert_eq!(&got, rule);
            assert!(
                out.contains("op=edit") && !out.contains("Write for a new"),
                "{rule}: {out}"
            );
            // `change` does not answer: the edit hook lets the agent's own tools write, and the words say so
            let mut hub =
                serving(&s, &code).answering("agents/can-answer", json!({"answers": false}));
            let (got, out) = refused(&mut hub, cmd);
            assert_eq!(&got, rule);
            assert!(
                out.contains("Write for a new") && !out.contains("op=edit"),
                "{rule}: {out}"
            );
            let mut hub = serving(&s, &code).answering("tx/holds", json!({"held": true}));
            let (got, out) = refused(&mut hub, cmd);
            assert_eq!(got, "deny-overlay", "{out}");
            assert!(out.contains("tx op=commit"), "{out}");
        }
        // the edit hook is relaxed: the agent's own tools write
        let mut hub = serving(&s, &code).answering(
            "settings/get:agents.hook-search",
            json!({"value": "relaxed"}),
        );
        let (_, out) = refused(&mut hub, &writes[0].1);
        assert!(out.contains("Write for a new"), "{out}");
    })
    .unwrap();
}

/// The refusal of the shell command CMD of the agent in the sandbox: its rule and its words.
fn refused_write(
    b: &saman::Blocking,
    s: &Sandbox,
    hub: &mut FakeHub,
    cmd: &str,
) -> (String, String) {
    let input = json!({"tool_name": "Bash", "session_id": "s1", "cwd": s.dir.path(),
                       "tool_input": {"command": cmd}});
    let d = run(b, s, hub, HookEvent::PreBash, input).unwrap();
    (d.rule, d.out.unwrap_or_default())
}

/// A redirect is a word of the shell. An arrow in a heredoc's body or a `>` in a quoted text or a comment is none, so
/// a write outside the served roots is not refused for it.
// [D] a fake hub
#[test]
fn an_arrow_in_a_heredoc_body_or_a_quoted_text_is_no_redirect() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        for cmd in [
            "cat > /tmp/notes.rs <<'EOF'\nfn n(x: u8) -> u32 {\n    match x { 1 => y, }\n}\nEOF",
            "cat <<EOF\nit's a -> b\nEOF",
            "echo \"a > src/held.rs\" <<EOF\nEOF",
            "cat <<EOF # > src/held.rs\nEOF",
            "git commit -m \"$(cat <<'EOF'\nsay \"no\" -> b\nEOF\n)\"",
        ] {
            let (rule, out) = refused_write(b, &s, &mut serving(&s, &code), cmd);
            assert!(!rule.starts_with("deny"), "{cmd}: {rule}: {out}");
        }
        // a quoted target is a redirect, and so is one of a command inside a quoted text
        let held = code.join("src/held.rs");
        let held = held.display();
        for cmd in [
            format!("cat > \"{held}\" <<EOF\nfn x() {{}}\nEOF"),
            format!("echo \"$(cat <<EOF > {held}\nit's\nEOF\n)\""),
        ] {
            let (rule, out) = refused_write(b, &s, &mut serving(&s, &code), &cmd);
            assert_eq!(rule, "deny-heredoc", "{cmd}: {out}");
        }
    })
    .unwrap();
}

/// The targets of one heredoc can lie in two checkouts: each is asked about by itself, so the refusal stays.
// [D] a fake hub
#[test]
fn each_target_of_a_shell_write_is_judged_on_its_own_checkout() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let other = s.dir.path().join("other");
        let mut hub = serving(&s, &code).answering(
            "search/list",
            json!({"roots": [{"root": code}, {"root": other}]}),
        );
        let cmd = format!(
            "cat > {} <<EOF > {}\nfn x() {{}}\nEOF",
            code.join("src/held.rs").display(),
            other.join("src/held.rs").display()
        );
        let (rule, out) = refused_write(b, &s, &mut hub, &cmd);
        assert_eq!(rule, "deny-heredoc", "{out}");
        let asked = hub.of("agents/can-answer");
        assert!(
            !asked.is_empty()
                && asked
                    .iter()
                    .all(|p| p["paths"].as_array().unwrap().len() == 1),
            "{asked:?}"
        );
    })
    .unwrap();
}

/// The two forms of a shell write of FILE, each with the rule that refuses it.
fn shell_writes(file: &Path) -> [(&'static str, String); 2] {
    let file = file.display();
    [
        (
            "deny-heredoc",
            format!("cat >> {file} <<EOF\nfn x() {{}}\nEOF"),
        ),
        ("deny-edit", format!("sed -i s/needle/x/ {file}")),
    ]
}

/// The edit hook lets the agent's own tools write a file that Hrafn does not hold: a refused shell write of it names
/// them.
// [D] a fake hub
#[test]
fn a_shell_write_of_a_file_that_hrafn_does_not_hold_names_the_agents_tools() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        for (rule, cmd) in shell_writes(&code.join("src/local.rs")) {
            let (got, out) = refused_write(b, &s, &mut serving(&s, &code), &cmd);
            assert_eq!(got, rule);
            assert!(
                out.contains("Write for a new") && !out.contains("op=edit"),
                "{rule}: {out}"
            );
        }
    })
    .unwrap();
}

/// A record's mirror is refused by the edit hook for every agent: so is a shell write of it, with the same words.
// [D] a fake hub
#[test]
fn a_shell_write_of_a_record_mirror_is_refused_as_an_edit_of_it() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let file = code.join("src/held.rs");
        for (_, cmd) in shell_writes(&file) {
            let mut hub = serving(&s, &code).answering(
                "records/mirrors",
                json!({"mirrors": [{"path": file, "state": "clean"}]}),
            );
            let (got, out) = refused_write(b, &s, &mut hub, &cmd);
            assert_eq!(got, "deny-mirror", "{out}");
            assert!(out.contains("mirror of the hub's records"), "{out}");
        }
    })
    .unwrap();
}

/// The edit hook makes a record write of an Edit of a memory file: a refused shell write of one names the agent's tools.
// [D] a fake hub
#[test]
fn a_shell_write_of_a_memory_file_names_the_agents_tools() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        for (rule, cmd) in shell_writes(&code.join("src/held.rs")) {
            let mut hub =
                serving(&s, &code).answering("records/mirror-kind", json!({"kind": "memory"}));
            let (got, out) = refused_write(b, &s, &mut hub, &cmd);
            assert_eq!(got, rule);
            assert!(out.contains("Write for a new"), "{rule}: {out}");
        }
    })
    .unwrap();
}

/// With several files the words are about those that the rule guards: the one that the edit hook refuses names the
/// call, and one in the overlay refuses the command.
// [D] a fake hub
#[test]
fn a_shell_write_of_several_files_is_judged_by_each_guarded_one() {
    saman::entry(|b| {
        let s = sandbox(b);
        let code = repository(b, &s);
        let (local, held) = (code.join("src/local.rs"), code.join("src/held.rs"));
        // above the project's folder, which is served: no rule guards it
        let outside = s.dir.path().with_extension("scratch.txt");
        for first in [&local, &outside] {
            let cmd = format!("sed -i s/needle/x/ {} {}", first.display(), held.display());
            let (got, out) = refused_write(b, &s, &mut serving(&s, &code), &cmd);
            assert_eq!(got, "deny-edit");
            assert!(
                out.contains("src/held.rs")
                    && !out.contains("src/local.rs")
                    && !out.contains("scratch.txt"),
                "{out}"
            );
            let mut hub = serving(&s, &code).answering(
                &format!("tx/holds:{}", held.display()),
                json!({"held": true}),
            );
            let (got, out) = refused_write(b, &s, &mut hub, &cmd);
            assert_eq!(got, "deny-overlay", "{out}");
        }
    })
    .unwrap();
}
