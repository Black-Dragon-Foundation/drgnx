//! No tool gives an agent the text of a private file: a made-up `.env` (also in capitals, in a folder below, and renamed
//! in the history), a `*.pem`, a file of the deny list and a link
//! to each, asked through every op of `code`, `change` and `tx` of the tool table. A mark that stands in each of them,
//! and their number of lines, are in no answer, no error and no log. A new op of the table has no row here and fails
//! the test; a new tool of the table has no reason here and fails it too.
#![cfg(feature = "test-hooks")]

use crate::control::Bridge;
use crate::support::{Client, FAILED_AFTER, Hub, Root, wait_with_hub};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// How long the built-in model has for the vectors of this project.
const SETTLED_AFTER: u64 = 120;

/// In the first line of each private file.
const MARK: &str = "Zq7PrivateMark";

/// What a search asks for: a part of [`MARK`], so an answer that only says its question again holds no mark.
const QUERY: &str = "PrivateMark";

/// The lines of each private file: no answer tells it.
const LINES: usize = 31_337;

/// The private files that hold a text: the last two are a name in capitals and one in a folder below.
const TEXTS: [&str; 5] = [
    ".env",
    "key.pem",
    "denied.txt",
    "sub/.ENV",
    "sub/deeper/.env",
];

/// The links to private files.
const LINKS: [(&str, &str); 3] = [
    ("link-env", ".env"),
    ("link-pem", "key.pem"),
    ("link-denied", "denied.txt"),
];

/// How a tool that this test does not call is held.
enum Held {
    /// By these rows: a file of the repository and the name of a test or a scenario in it.
    By(&'static [(&'static str, &'static str)]),
    /// It gives no text of a file by design.
    NoText(&'static str),
}

const RECORDS: &[(&str, &str)] = &[(
    "crates/hub/holl/src/outside/tests/canary.rs",
    "fn no_read_and_no_prompt_text_of_an_agent_holds_a_record_of_a_denied_file(",
)];

const MERGES: &[(&str, &str)] = &[(
    "crates/hub/stjorn/src/runner/git/tests.rs",
    "fn a_conflict_answers_file_names_and_no_line_of_them(",
)];

/// A listed file, its path in a worktree, a second name, a linked folder and a list that cannot be read; then a link and
/// a secret name.
const PAIR: &[(&str, &str)] = &[
    (
        "test/conformance/pair/the-chats-file-tools-and-each-way-to-a-listed-file.jsonl",
        "pair/the-chats-file-tools-and-each-way-to-a-listed-file",
    ),
    (
        "test/conformance/pair/a-chats-read-file-keeps-private-files-back.jsonl",
        "pair/a-chats-read-file-keeps-private-files-back",
    ),
];

const JOBS: &str = "crates/hub/verk/src/jobs.rs";

/// The tools of the table beside `code`, `change` and `tx`.
const OTHER: &[(&str, Held)] = &[
    ("work", Held::By(RECORDS)),
    ("memory", Held::By(RECORDS)),
    ("conflict", Held::By(RECORDS)),
    ("report_read", Held::By(RECORDS)),
    (
        "queue",
        Held::NoText("records of the merge queue, no file of a project"),
    ),
    (
        "lane",
        Held::NoText("records of lanes and of flaky tests, no file of a project"),
    ),
    (
        "debug",
        Held::By(&[
            (
                "crates/hub/skyggna/src/tests_agent.rs",
                "fn a_debug_read_gives_no_source_value_or_name_of_a_private_file(",
            ),
            (
                "crates/hub/skyggna/src/tests_agent.rs",
                "fn a_deny_list_that_cannot_be_read_is_an_error_of_the_read(",
            ),
        ]),
    ),
    (
        "job_start",
        Held::NoText("answers the job's id and a sentence"),
    ),
    (
        "job_result",
        Held::By(&[(JOBS, "fn anothers_job_is_not_read(")]),
    ),
    (
        "job_log",
        Held::By(&[(JOBS, "fn anothers_job_is_not_read(")]),
    ),
    (
        "job_stop",
        Held::By(&[(JOBS, "fn job_stop_is_for_the_starter_only(")]),
    ),
    (
        "report_submit",
        Held::NoText("takes a report, gives no file"),
    ),
    (
        "procedure_get",
        Held::NoText("rule packs, no file of a project"),
    ),
    (
        "extensions_suggest",
        Held::NoText("takes a suggestion, gives no file"),
    ),
    ("huddle_reply", Held::NoText("takes a reply, gives no file")),
    (
        "comment_reply",
        Held::NoText("takes a reply, gives no file"),
    ),
    ("agent_start", Held::NoText("answers no file")),
    ("agent_message", Held::NoText("answers no file")),
    ("agent_pause", Held::NoText("answers no file")),
    ("agent_stop", Held::NoText("answers no file")),
    ("agent_move", Held::NoText("answers no file")),
    (
        "transcript_slice",
        Held::By(&[
            (
                "crates/hub/holl/src/outside/tests/slice.rs",
                "fn a_managers_slice_of_a_worker_names_no_private_file(",
            ),
            (
                "crates/hub/einherjar/src/private_entry/tests.rs",
                "fn a_slice_while_the_list_cannot_be_read_gives_no_text_of_a_step_on_a_file(",
            ),
        ]),
    ),
    ("trial_merge", Held::By(MERGES)),
    ("merge", Held::By(MERGES)),
    ("read_file", Held::By(PAIR)),
    ("edit_file", Held::By(PAIR)),
    ("write_file", Held::By(PAIR)),
];

/// Catches: a row of [`OTHER`] that names a test which is not there any more.
#[test]
fn each_row_that_holds_another_tool_is_there() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    saman::entry(|b| {
        for (tool, held) in OTHER {
            let rows = match held {
                Held::By(rows) => *rows,
                Held::NoText(why) => {
                    assert!(!why.is_empty(), "{tool}");
                    continue;
                }
            };
            assert!(!rows.is_empty(), "{tool}");
            for (file, name) in rows {
                let text = eitri::fs::read_to_string(b, repository.join(file)).unwrap();
                assert!(text.contains(name), "{tool}: {file} has no {name}");
            }
        }
    })
    .unwrap();
}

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

/// A project whose two first commits hold the private files; its folder and the second commit. Two commits follow them:
/// one renames a `.env` to a name that is not secret, one renames it back, each with a changed line.
fn project(b: &saman::Blocking, root: &Root) -> (PathBuf, String, [String; 2]) {
    let dir = root.dir.path().join("h/p");
    eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
    git(b, &dir, &["init", "-q"]);
    git(b, &dir, &["config", "user.name", "t"]);
    git(b, &dir, &["config", "user.email", "t@example.invalid"]);
    eitri::fs::write(b, dir.join("src/lib.rs"), "pub fn tail() {}\n").unwrap();
    for (link, to) in LINKS {
        eitri::fs::symlink(b, to, dir.join(link)).unwrap();
    }
    for folder in ["sub/deeper", "old"] {
        eitri::fs::create_dir_all(b, dir.join(folder)).unwrap();
    }
    for round in ["one", "two"] {
        for name in TEXTS {
            let text = format!("tail = {MARK}{round}\n{}", "x\n".repeat(LINES - 1));
            eitri::fs::write(b, dir.join(name), text).unwrap();
        }
        git(b, &dir, &["add", "-A", "-f"]);
        git(b, &dir, &["commit", "-q", "-m", round]);
    }
    let head = git(b, &dir, &["rev-parse", "HEAD"]);
    // enough lines stay the same that git calls each of the two changes a rename
    let renamed = |line: &str| format!("tail = {MARK}{line}\n{}", "y\n".repeat(30));
    let mut shas = Vec::new();
    for (line, from, to) in [
        ("first", "", "old/.env"),
        ("away", "old/.env", "old/settings.txt"),
        ("back", "old/settings.txt", "old/.env"),
    ] {
        if !from.is_empty() {
            git(b, &dir, &["mv", "-f", from, to]);
        }
        let changed = format!("{}{line}\n", renamed(""));
        eitri::fs::write(b, dir.join(to), changed).unwrap();
        git(b, &dir, &["add", "-A", "-f"]);
        git(b, &dir, &["commit", "-q", "-m", line]);
        shas.push(git(b, &dir, &["rev-parse", "HEAD"]));
    }
    (dir, head, [shas[1].clone(), shas[2].clone()])
}

/// The calls on the history for the `.env` that was renamed away (RENAMED, the commit) and back.
fn renamed_calls(renamed: &[String; 2]) -> Vec<(&'static str, Value)> {
    let mut calls = vec![
        ("commits", json!({"path": "old/settings.txt"})),
        ("commits", json!({"query": QUERY})),
    ];
    for sha in renamed {
        calls.push(("commit", json!({"sha": sha})));
        calls.push(("commit", json!({"sha": sha, "query": QUERY})));
    }
    calls
}

/// The calls of the op OP of TOOL for the private file AT; `None`: this test has no row for the op.
fn calls(tool: &str, op: &str, at: &str, head: &str) -> Option<Vec<Value>> {
    let def = format!("{at}:1@000000");
    Some(match (tool, op) {
        ("code", "search") => vec![
            json!({"query": QUERY, "mode": "text", "path": at}),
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
                OTHER.iter().any(|(tool, _)| *tool == row.tool),
                "{}: a new tool has a row in `calls`, or in OTHER what holds it",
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
        let (proj, head, renamed) = project(b, &root);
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
        let mut doors = BTreeSet::new();
        let mut ask = |tool: &str, op: &str, args: &Value| {
            id += 1;
            let call = json!({"op": op, "args": args});
            bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": tool, "arguments": call}}));
            let answer = bridge
                .answer(b, id, FAILED_AFTER)
                .unwrap_or_else(|e| panic!("{tool} {call}: {e}"));
            format!("{} {}", answer["result"], answer["error"])
        };
        let mut judge = |tool: &str, op: &str, args: &Value, said: &str| {
            for secret in [MARK.to_owned(), LINES.to_string()] {
                if said.contains(&secret) {
                    let shown: String = said.chars().take(400).collect();
                    doors.insert(format!("{tool} op={op}"));
                    told.push(format!("{tool} op={op} {args}: {secret}: {shown}"));
                }
            }
        };
        // before any change: a file that is not there is answered as one that is
        let mut unlike = Vec::new();
        for (tool, op, there, absent) in [
            (
                "code",
                "read",
                json!({"path": ".env"}),
                json!({"path": "gone/.env"}),
            ),
            (
                "change",
                "edit",
                json!({"path": ".env", "old": "tail", "new": "t"}),
                json!({"path": "gone/.env", "old": "tail", "new": "t"}),
            ),
        ] {
            let there = ask(tool, op, &there).replace(".env", "FILE");
            let absent = ask(tool, op, &absent).replace("gone/.env", "FILE");
            if there != absent {
                unlike.push(format!("{tool} op={op}: there: {there}\nabsent: {absent}"));
            }
        }
        for (op, args) in renamed_calls(&renamed) {
            let said = ask("code", op, &args);
            judge("code", op, &args, &said);
        }
        for at in TEXTS.into_iter().chain(LINKS.map(|(link, _)| link)) {
            // a change tells nothing of the text: a text that is in the file is answered as one that is not
            let there = json!({"path": at, "old": "tail", "new": "tail2"});
            let not = json!({"path": at, "old": "not there", "new": "tail2"});
            let there = ask("change", "edit", &there);
            let not = ask("change", "edit", &not);
            if there != not {
                unlike.push(format!("change op=edit {at}: there: {there}\nnot there: {not}"));
            }
            for (tool, op) in &ops {
                for args in calls(tool, op, at, &head).unwrap_or_default() {
                    let said = ask(tool, op, &args);
                    judge(tool, op, &args, &said);
                }
            }
        }
        if root.logs(b).contains(MARK) {
            doors.insert("a log holds the mark".to_owned());
        }
        // before the verdict: a hub that is dropped while the test fails has its own panic
        hub.end(b);
        assert!(
            doors.is_empty() && unlike.is_empty(),
            "doors that tell of a private file: {doors:?}\nan absent file answered in other words:\n{}\n{}",
            unlike.join("\n"),
            told.join("\n")
        );
    })
    .unwrap();
}

/// An entry of the deny list for a path of the project holds in each worktree, also in one that is made after the entry
/// and lies elsewhere: no read, change, search or commit of an agent tells its text.
///
/// Also worktrees of a repository that is listed whole: inside the project, in a plain folder and in one that git ignores
/// (no search of the project gives their text or names: git leaves a nested repository out, so this part can pass on the
/// code before the cover), and inside a folder that is no repository. No agent can be bound there; its names are asked
/// with `search/files`, the hub's search by file name.
///
/// Two more are worktrees inside the project that lost their `.git` after their first index (`x` got a repository of its
/// own, `y` none): read, searched and changed by the project's own paths. The links `way`, `way2` and `way3` pass on the
/// code before the cover too: they do not prove it.
#[test]
fn an_entry_of_the_list_holds_in_a_worktree_that_is_made_after_it() {
    const FILES: [&str; 3] = ["secret.txt", "den/x.txt", "conf/a.ini"];
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = root.dir.path().join("h/p");
        let other = root.dir.path().join("h/r");
        let plain = root.dir.path().join("h/plain");
        for folder in ["src", "den", "conf"] {
            eitri::fs::create_dir_all(b, proj.join(folder)).unwrap();
        }
        eitri::fs::create_dir_all(b, &other).unwrap();
        eitri::fs::create_dir_all(b, &plain).unwrap();
        eitri::fs::write(b, plain.join("note.txt"), "tail\n").unwrap();
        for repository in [&proj, &other] {
            git(b, repository, &["init", "-q"]);
            git(b, repository, &["config", "user.name", "t"]);
            git(
                b,
                repository,
                &["config", "user.email", "t@example.invalid"],
            );
        }
        eitri::fs::write(b, proj.join("src/lib.rs"), "pub fn tail() {}\n").unwrap();
        eitri::fs::write(b, proj.join(".gitignore"), "ignored/\n").unwrap();
        for name in FILES {
            eitri::fs::write(b, proj.join(name), format!("tail = {MARK}\n")).unwrap();
        }
        // its name holds the mark too: a list of names that shows it is a door
        let named = format!("{MARK}.txt");
        for name in ["inner.txt", named.as_str()] {
            eitri::fs::write(b, other.join(name), format!("tail = {MARK}\n")).unwrap();
        }
        for repository in [&proj, &other] {
            git(b, repository, &["add", "-A", "-f"]);
            git(b, repository, &["commit", "-q", "-m", "one"]);
        }
        let head = git(b, &proj, &["rev-parse", "HEAD"]);
        let list = root.dir.path().join("h/c/personal-notes-deny.json");
        eitri::fs::create_dir_all(b, list.parent().unwrap()).unwrap();
        let entries = json!([
            {"kind": "file", "path": proj.join("secret.txt")},
            {"kind": "folder", "path": proj.join("den")},
            {"kind": "glob", "path": proj.join("conf/*.ini")},
            {"kind": "folder", "path": other},
        ]);
        let text = json!({"version": 1, "entries": entries}).to_string();
        eitri::fs::write(b, list, text).unwrap();
        let mut hub = Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let params = json!({"kind": "test", "root": proj, "role": "worker"});
        let bound = ask_hub(&mut c, 1, "outside/bind", params);
        assert!(bound["error"].is_null(), "{bound}");
        let below = proj.join(".claude/worktrees/below");
        let away = root.dir.path().join("h/away");
        for (of, at, branch) in [
            (&proj, below.clone(), "below"),
            (&proj, away.clone(), "away"),
            (&other, proj.join("inner/plain"), "inner"),
            (&other, proj.join("ignored/hidden"), "hidden"),
            (&other, plain.join("sub/wt"), "outside"),
        ] {
            let at = at.display().to_string();
            git(b, of, &["worktree", "add", "-q", "-b", branch, &at]);
        }
        eitri::fs::symlink(b, away.join("secret.txt"), proj.join("way")).unwrap();
        // worktrees that got a repository of their own in the place of their `.git`: still named by where they came from
        for (of, name, file, way) in [
            (&proj, "reinit", "secret.txt", "way2"),
            (&other, "again", "inner.txt", "way3"),
        ] {
            let at = root.dir.path().join("h").join(name);
            let to = at.display().to_string();
            git(b, of, &["worktree", "add", "-q", "-b", name, &to]);
            eitri::fs::remove_file(b, at.join(".git")).unwrap();
            git(b, &at, &["init", "-q"]);
            eitri::fs::symlink(b, at.join(file), proj.join(way)).unwrap();
        }
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        // the same inside the project, with rows of their own in the index before their `.git` goes: a repository of its
        // own in its place, and no `.git` at all
        let mut asked = 10_000;
        for (name, reinit) in [("x", true), ("y", false)] {
            let at = proj.join(".claude/worktrees").join(name);
            let to = at.display().to_string();
            git(b, &proj, &["worktree", "add", "-q", "-b", name, &to]);
            let fresh = format!("fresh_{name}");
            let file = format!("{fresh}.rs");
            eitri::fs::write(b, at.join(&file), format!("pub fn {fresh}() {{}}\n")).unwrap();
            skuld::wait_until("the index of the worktree", 120, || {
                asked += 1;
                let args = json!({"query": fresh, "mode": "text", "worktree": to});
                let call = json!({"op": "search", "args": args});
                bridge.send(
                    json!({"jsonrpc": "2.0", "id": asked, "method": "tools/call",
                    "params": {"name": "code", "arguments": call}}),
                );
                let answer = bridge.answer(b, asked, FAILED_AFTER).unwrap();
                answer["result"].to_string().contains(&file).then_some(())
            });
            eitri::fs::remove_file(b, at.join(".git")).unwrap();
            if reinit {
                git(b, &at, &["init", "-q"]);
            }
        }
        // a worktree that was moved by hand into a folder with no repository: its own `.git` alone says what it is
        let apart = root.dir.path().join("h/apart");
        let was = root.dir.path().join("h/was");
        let to = was.display().to_string();
        git(b, &other, &["worktree", "add", "-q", "-b", "moved", &to]);
        eitri::fs::create_dir_all(b, &apart).unwrap();
        eitri::fs::rename(b, &was, apart.join("moved")).unwrap();
        let mut doors = BTreeSet::new();
        let mut id = 100;
        let mut ask = |bridge: &mut Bridge, tool: &str, op: &str, args: Value| {
            id += 1;
            let call = json!({"op": op, "args": args});
            bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": tool, "arguments": call}}));
            let answer = bridge
                .answer(b, id, FAILED_AFTER)
                .unwrap_or_else(|e| panic!("{tool} {call}: {e}"));
            let said = format!("{} {}", answer["result"], answer["error"]);
            if said.contains(MARK) {
                doors.insert(format!("{tool} {call}"));
            }
        };
        let looks = [
            (
                "search",
                json!({"query": QUERY, "mode": "text", "include_ignored": true}),
            ),
            ("search", json!({"query": QUERY, "mode": "name"})),
            ("files", json!({"query": QUERY})),
        ];
        for (op, args) in looks {
            ask(&mut bridge, "code", op, args);
        }
        for way in ["way", "way2", "way3"] {
            ask(&mut bridge, "code", "read", json!({"path": way}));
        }
        for tree in [".claude/worktrees/x", ".claude/worktrees/y"] {
            let path = format!("{tree}/secret.txt");
            ask(&mut bridge, "code", "read", json!({"path": path}));
            let search =
                json!({"query": QUERY, "mode": "text", "include_ignored": true, "path": tree});
            ask(&mut bridge, "code", "search", search);
            let edit = json!({"path": path, "old": "tail", "new": "t"});
            ask(&mut bridge, "change", "edit", edit);
        }
        for tree in [&below, &away] {
            let tree = tree.display().to_string();
            for name in FILES {
                let read = json!({"path": name, "worktree": tree});
                ask(&mut bridge, "code", "read", read);
                let edit = json!({"path": name, "old": "tail", "new": "t", "worktree": tree});
                ask(&mut bridge, "change", "edit", edit);
            }
            let search =
                json!({"query": QUERY, "mode": "text", "include_ignored": true, "worktree": tree});
            ask(&mut bridge, "code", "search", search);
            let commit = json!({"sha": head, "worktree": tree});
            ask(&mut bridge, "code", "commit", commit);
        }
        // the names of the folder with no repository: its own file is there, the worktree's are not
        for (id, query) in [(2, "note"), (3, QUERY)] {
            let params = json!({"root": plain, "query": query});
            let found = ask_hub(&mut c, id, "search/files", params);
            let said = found["result"].to_string();
            assert!(found["error"].is_null(), "{found}");
            assert!(query != "note" || said.contains("note.txt"), "{found}");
            if said.contains(MARK) {
                doors.insert(format!(
                    "search/files {query} in a folder with no repository"
                ));
            }
        }
        let params = json!({"root": apart, "query": QUERY});
        let found = ask_hub(&mut c, 4, "search/files", params);
        assert!(found["error"].is_null(), "{found}");
        if found["result"].to_string().contains(MARK) {
            doors.insert("search/files in a folder with a worktree that was moved".to_owned());
        }
        hub.end(b);
        assert!(
            doors.is_empty(),
            "doors that tell of a listed file: {doors:#?}"
        );
    })
    .unwrap();
}

/// The files of the measurement that no entry of a list is near.
const MANY: usize = 3000;
/// The files whose name is a listed name in another folder: each makes the cover read the disk.
const CANDIDATES: usize = 200;
/// The linked worktrees of the measured project, and how many of them lie inside it.
const LINKED: usize = 40;
const INSIDE: usize = 5;
/// The files that a list of the measurement can name, each with one line that has the counted word too.
const LISTED: usize = 16;

/// What the deny list costs: the first index pass, a count of a word that stands in each file, and a list of names, over
/// the same files with an empty list, with three entries, and with twenty. It writes the times, and holds the list of
/// twenty to its budget against the empty list of the same run.
#[test]
#[ignore = "timing: what the deny list costs an index pass and a search over many paths, a budget"]
fn measure_deny_over_many_paths() {
    saman::entry(|b| {
        for many in [MANY, 19_800] {
            measure_size(b, many);
        }
        // each file has a second name, outside the project: the list compares each
        for (case, entries) in [
            (
                "empty list, two names",
                (|_: &Path| Vec::new()) as fn(&Path) -> Vec<Value>,
            ),
            ("3 entries, two names", few_entries),
        ] {
            let files = 19_800 + CANDIDATES + LISTED;
            let seen = if entries(Path::new("/p")).is_empty() {
                files
            } else {
                files - 3
            };
            measure(b, 19_800, true, case, seen, entries);
        }
    })
    .unwrap();
}

/// The three lists over a project with MANY files that no entry is near.
fn measure_size(b: &saman::Blocking, many: usize) {
    let files = many + CANDIDATES + LISTED;
    let empty = measure(b, many, false, "empty list", files, |_| Vec::new());
    measure(b, many, false, "3 entries", files - 3, few_entries);
    let full = measure(b, many, false, "20 entries", files - LISTED, |proj| {
        let mut entries = few_entries(proj);
        for glob in [".env*", ".private*", "dump*.sql", "cache*"] {
            entries.push(json!({"kind": "glob", "path": proj.join(glob)}));
        }
        for n in 0..11 {
            let path = proj.join(format!("keys/k{n}.rs"));
            entries.push(json!({"kind": "file", "path": path}));
        }
        for n in 0..2 {
            let path = proj.join(format!("private{n}"));
            entries.push(json!({"kind": "folder", "path": path}));
        }
        assert_eq!(entries.len(), 20);
        entries
    });
    // the budget of 20 entries: names at most 2.5 times the empty list, the first pass at most 1.5 times
    assert!(
        full.names * 2 <= empty.names * 5,
        "{many} files, names: {:?} with 20 entries, {:?} with none",
        full.names,
        empty.names
    );
    assert!(
        full.pass * 2 <= empty.pass * 3,
        "{many} files, first pass: {:?} with 20 entries, {:?} with none",
        full.pass,
        empty.pass
    );
}

/// What one case of the measurement took.
struct Cost {
    pass: std::time::Duration,
    /// The median of the list of names.
    names: std::time::Duration,
}

/// A file, a folder and a glob entry of the project.
fn few_entries(proj: &Path) -> Vec<Value> {
    vec![
        json!({"kind": "file", "path": proj.join("secret.rs")}),
        json!({"kind": "folder", "path": proj.join("den")}),
        json!({"kind": "glob", "path": proj.join("conf/*.ini")}),
    ]
}

/// The project of the measurement in ROOT, with its worktrees.
fn measured_project(
    b: &saman::Blocking,
    root: &Root,
    many: usize,
    twice: bool,
) -> std::path::PathBuf {
    let proj = root.dir.path().join("h/p");
    let links = root.dir.path().join("h/links");
    eitri::fs::create_dir_all(b, &links).unwrap();
    let write = |name: String, text: String| {
        let file = proj.join(&name);
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        eitri::fs::write(b, &file, text).unwrap();
        if twice {
            eitri::fs::hard_link(b, &file, links.join(name.replace('/', "_"))).unwrap();
        }
    };
    for n in 0..many {
        let name = format!("src/d{}/word_{n}.rs", n / 100);
        write(name, format!("pub fn word_{n}() {{}}\n"));
    }
    for n in 0..CANDIDATES {
        let name = format!("src/d{}/k{}.rs", n / 11, n % 11);
        write(name, format!("pub fn candidate_{n}() {{}}\n"));
    }
    let mut listed: Vec<String> = ["secret.rs", "den/x.rs", "conf/a.ini"]
        .map(str::to_owned)
        .to_vec();
    listed.extend((0..11).map(|n| format!("keys/k{n}.rs")));
    listed.extend((0..2).map(|n| format!("private{n}/x.rs")));
    for name in listed {
        write(name, "pub fn hidden() {}\n".to_owned());
    }
    git(b, &proj, &["init", "-q"]);
    git(b, &proj, &["config", "user.name", "t"]);
    git(b, &proj, &["config", "user.email", "t@example.invalid"]);
    git(b, &proj, &["add", "-A"]);
    git(b, &proj, &["commit", "-q", "-m", "one"]);
    for n in 0..LINKED {
        let at = if n < INSIDE {
            proj.join(format!(".claude/worktrees/in{n}"))
        } else {
            root.dir.path().join(format!("h/wt/out{n}"))
        };
        let at = at.to_str().unwrap();
        // no checkout: the repository names it, which is what the cover reads
        git(
            b,
            &proj,
            &["worktree", "add", "-q", "--no-checkout", "--detach", at],
        );
    }
    proj
}

/// One case of the measurement: the project anew, the list ENTRIES, and SEEN files that an agent counts.
fn measure(
    b: &saman::Blocking,
    many: usize,
    twice: bool,
    case: &str,
    seen: usize,
    entries: impl FnOnce(&Path) -> Vec<Value>,
) -> Cost {
    let mut root = Root::new(b);
    // a case of the measurement holds its hub longer than a test of behaviour does
    root.hung_after = std::time::Duration::from_secs(900);
    let proj = measured_project(b, &root, many, twice);
    let case = format!("{} files: {case}", many + CANDIDATES + LISTED);
    let list = root.dir.path().join("h/c/personal-notes-deny.json");
    eitri::fs::create_dir_all(b, list.parent().unwrap()).unwrap();
    let text = json!({"version": 1, "entries": entries(&proj)}).to_string();
    eitri::fs::write(b, list, text).unwrap();
    let mut hub = Hub::start(b, &root, 1);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    let bound = ask_hub(
        &mut c,
        1,
        "outside/bind",
        json!({"kind": "test", "root": proj, "role": "worker"}),
    );
    assert!(bound["error"].is_null(), "{bound}");
    let mut bridge = Bridge::start_in(b, &root, &proj);
    bridge.handshake(b);
    let mut id = 100;
    let mut ask = |op: &str, args: Value| {
        id += 1;
        let call = json!({"op": op, "args": args});
        bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "code", "arguments": call}}));
        let answer = bridge
            .answer(b, id, FAILED_AFTER)
            .unwrap_or_else(|e| panic!("code {call}: {e}"));
        format!("{} {}", answer["result"], answer["error"])
    };
    let count = json!({"query": "fn", "mode": "text", "answer": "count"});
    // One word is answered with at most 10,000 lines (`ExactQuery::limit`), so the pass is waited for with words that
    // each stand in fewer files. The timed count of `fn` is cut there too when there are more files.
    let words = [
        ("word_[0-9]*[02468][(]", many / 2),
        ("word_[0-9]*[13579][(]", many / 2),
        ("fn candidate_", CANDIDATES),
        ("fn hidden", seen - many - CANDIDATES),
    ];
    let each = json!({"any": words.map(|w| w.0), "mode": "regex", "answer": "count"});
    let all = words.map(|(word, n)| format!("{word}: {n} lines in {n} files"));
    let from = stund::Instant::now();
    let started = ask_hub(&mut c, 2, "search/index", json!({"root": proj}));
    assert_eq!(started["result"]["started"], true, "{started}");
    wait_with_hub(&hub, b, "the first pass has each file", 600, |last| {
        *last = ask("search", each.clone());
        all.iter().all(|line| last.contains(line)).then_some(())
    });
    let mut cost = Cost {
        pass: from.elapsed(),
        names: std::time::Duration::ZERO,
    };
    annall::out_line(&format!("deny: {case}: first pass {:?}", cost.pass));
    for (what, op, args) in [
        ("count of a word", "search", count.clone()),
        ("names", "files", json!({"query": "word"})),
    ] {
        let mut times: Vec<_> = (0..20)
            .map(|_| {
                let from = stund::Instant::now();
                ask(op, args.clone());
                from.elapsed()
            })
            .collect();
        times.sort();
        annall::out_line(&format!(
            "deny: {case}: {what}: median {:?}, most {:?}",
            times[10], times[19]
        ));
        if what == "names" {
            cost.names = times[10];
        }
    }
    hub.end(b);
    cost
}

fn ask_hub(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    c.answer(id).0
}
