//! What an agent pays for `code`, `change` and `tx`, beside the shell: the questions of
//! `test/fixtures/tool-cost/questions.jsonl` over its frozen tree, asked of a real hub through the bridge, in a linked
//! worktree with one file changed and not committed, and run as shell commands on a second worktree of the same tree.
//!
//! Each answer of ours must hold each fact of the right answer, so that no tool wins by leaving out; an edit must leave
//! the files as the shell's command leaves them, byte for byte. Then the tokens ([`raun::tokens`]) are compared: for each
//! question, each op and each task, and a second time with the call text counted five times, because the agent writes it.
#![cfg(feature = "test-hooks")]

use crate::control::{Bridge, tool_text};
use crate::support::{Client, FAILED_AFTER, Hub, Root};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const QUESTIONS: &str = include_str!("../../../../test/fixtures/tool-cost/questions.jsonl");

macro_rules! tree {
    ($($path:literal),+) => {
        [$(($path, include_str!(concat!("../../../../test/fixtures/tool-cost/tree/", $path)))),+]
    };
}

const TREE: [(&str, &str); 11] = tree!(
    "src/handle.rs",
    "src/fold.rs",
    "src/read.rs",
    "src/hold.rs",
    "src/short.rs",
    "src/worktree.rs",
    "src/check.rs",
    "src/sandbox.rs",
    "src/lib.rs",
    "docs/search.md",
    "settings.toml"
);

/// What the call costs beside its text: the real output of a turn over the count of its text, of 2026-12-29.
const OUR_CALL: f64 = 64.0;
const SHELL_CALL: f64 = 54.0;
/// How far above the shell one question may be without a reason.
const ALLOWED: f64 = 20.0;
/// The call text counts this much in the second sum: the agent writes it.
const WRITTEN: f64 = 5.0;

/// The reasons that let one question be above the shell, each with its limit: a definition row also says where it ends;
/// a change shows what it changed.
const REASONS: [(&str, f64); 2] = [("end-lines", 1.4), ("shown-change", 1.5)];

/// The limit of the sum of an op or a task, as a part of the shell's.
fn limit(of: &str) -> f64 {
    match of {
        "outline" => 1.05,
        "replace" => 1.5,
        "change-in-many-files" => 1.15,
        _ => 1.0,
    }
}

#[derive(Default, Clone, Copy)]
struct Cost {
    answer: f64,
    call: f64,
}

impl Cost {
    fn of(call: &str, per_call: f64, answer: &str) -> Cost {
        Cost {
            answer: raun::tokens::PER_ANSWER + raun::tokens::of(answer),
            call: per_call + raun::tokens::of(call),
        }
    }

    fn add(&mut self, other: Cost) {
        self.answer += other.answer;
        self.call += other.call;
    }

    fn total(self) -> f64 {
        self.answer + self.call
    }

    fn written(self) -> f64 {
        self.answer + WRITTEN * self.call
    }
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// The project at `h/p`, its worktree `wt` (our tools) and its worktree `sh` (the shell), each with the same file
/// changed and not committed.
fn project(b: &saman::Blocking, root: &Root) -> (PathBuf, PathBuf, PathBuf) {
    let proj = root.dir.path().join("h/p");
    for dir in ["src", "docs"] {
        eitri::fs::create_dir_all(b, proj.join(dir)).unwrap();
    }
    for (path, text) in TREE {
        eitri::fs::write(b, proj.join(path), text).unwrap();
    }
    git(b, &proj, &["init", "-q", "-b", "main"]);
    git(b, &proj, &["config", "user.name", "t"]);
    git(b, &proj, &["config", "user.email", "t@example.invalid"]);
    git(b, &proj, &["add", "-A"]);
    git(b, &proj, &["commit", "-q", "-m", "one"]);
    let [wt, sh] = ["wt", "sh"].map(|name| {
        let dir = root.dir.path().join("h").join(name);
        git(
            b,
            &proj,
            &["worktree", "add", "-q", "-b", name, dir.to_str().unwrap()],
        );
        let file = dir.join("src/lib.rs");
        let text = eitri::read_string(b, &file, 1 << 20).unwrap();
        eitri::fs::write(b, &file, format!("{text}// not committed\n")).unwrap();
        dir
    });
    (proj, wt, sh)
}

fn shell(b: &saman::Blocking, dir: &Path, script: &str) -> String {
    let out = holl::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .output(b)
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Agent {
    bridge: Bridge,
    id: u64,
}

impl Agent {
    /// The answer to one call, and its cost.
    fn ask(
        &mut self,
        b: &saman::Blocking,
        tool: &str,
        op: &str,
        mut args: Value,
    ) -> (String, Cost) {
        args["worktree"] = json!("wt");
        let arguments = json!({"op": op, "args": args});
        self.id += 1;
        self.bridge.send(
            json!({"jsonrpc": "2.0", "id": self.id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments.clone()}}),
        );
        let answer = self
            .bridge
            .answer(b, self.id, FAILED_AFTER)
            .unwrap_or_else(|e| panic!("{tool} {arguments}: {e}"));
        let text = tool_text(&answer);
        assert_ne!(
            answer["result"]["isError"],
            json!(true),
            "{arguments}: {text}"
        );
        assert!(answer["error"].is_null(), "{arguments}: {answer}");
        let cost = Cost::of(&arguments.to_string(), OUR_CALL, &text);
        (text, cost)
    }
}

/// The path with the range and the proof that a read ends with: what `change` takes as `at`.
fn at_of(path: &str, read: &str) -> String {
    let proof = read
        .lines()
        .rev()
        .find_map(|line| {
            let at = &line[line.find('@')?..];
            at[1..]
                .starts_with(|c: char| c.is_ascii_digit())
                .then_some(at)
        })
        .unwrap_or_else(|| panic!("no proof in the read of {path}: {read}"));
    format!("{path}{}", proof.trim_end())
}

/// The facts of the rows of `grep -rn`: each file, each line number and the text of the line.
fn rows(found: &str) -> Vec<String> {
    found
        .lines()
        .flat_map(|row| {
            let mut parts = row.splitn(3, ':');
            let (path, line, text) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default().trim(),
            );
            // a long line is cut around the hit
            let text = (text.len() <= 100).then(|| text.to_owned());
            [Some(path.to_owned()), Some(format!("{line}:")), text]
        })
        .flatten()
        .collect()
}

struct Answer {
    ours: String,
    theirs: String,
    cost: Cost,
    shell: Cost,
    must: Vec<String>,
}

fn one(
    b: &saman::Blocking,
    agent: &mut Agent,
    wt: &Path,
    sh: &Path,
    q: &Value,
    problems: &mut Vec<String>,
) -> Answer {
    let str_of = |key: &str| q[key].as_str().unwrap_or_default().to_owned();
    let (id, op, path) = (str_of("id"), str_of("op"), str_of("path"));
    let listed = || -> Vec<String> {
        q["must"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(change) = q.get("change") {
        let mut change = change.clone();
        let mut cost = Cost::default();
        let mut shell_cost = Cost::default();
        // the lines that an edit by text needs: a read, on both sides
        if let Some(read) = q.get("read") {
            let path = read["path"].as_str().unwrap();
            let lines = read["lines"].as_str().unwrap();
            let (text, asked) = agent.ask(b, "code", "read", json!({"path": path, "lines": lines}));
            cost.add(asked);
            let script = format!("sed -n '{}p' {path}", lines.replace('-', ","));
            let out = shell(b, sh, &script);
            shell_cost.add(Cost::of(&script, SHELL_CALL, &out));
            let at = at_of(path, &text);
            for c in change["changes"].as_array_mut().unwrap() {
                c["at"] = json!(at);
            }
        }
        change["commit"] = json!(true);
        let change_op = q["change_op"].as_str().unwrap_or("edit");
        let (ours, asked) = agent.ask(b, "change", change_op, change);
        cost.add(asked);
        let script = str_of("shell");
        let theirs = shell(b, sh, &script);
        shell_cost.add(Cost::of(&script, SHELL_CALL, &theirs));
        for file in q["files"].as_array().unwrap() {
            let file = file.as_str().unwrap();
            let read = |dir: &Path| eitri::read_string(b, &dir.join(file), 1 << 20).unwrap();
            if read(wt) != read(sh) {
                problems.push(format!(
                    "{id}: {file} is not as the shell leaves it\n{ours}"
                ));
            }
        }
        let must = q["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str())
            .map(str::to_owned)
            .collect();
        return Answer {
            ours,
            theirs: String::new(),
            cost,
            shell: shell_cost,
            must,
        };
    }
    let (args, script, must) = match op.as_str() {
        "read" => {
            let lines = str_of("lines");
            let (from, to) = lines.split_once('-').unwrap();
            let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
            let file = eitri::read_string(b, &wt.join(&path), 1 << 20).unwrap();
            let mut must: Vec<String> = file
                .lines()
                .skip(from - 1)
                .take(to + 1 - from)
                .map(str::to_owned)
                .collect();
            must.push(format!("@{from}-{}", to.min(file.lines().count())));
            (
                json!({"path": path, "lines": lines}),
                format!("sed -n '{from},{to}p' {path}"),
                must,
            )
        }
        "search" => (
            json!({"query": str_of("word"), "mode": "text"}),
            format!("grep -rnF '{}' src docs settings.toml", str_of("word")),
            Vec::new(),
        ),
        "usages" => (
            json!({"name": str_of("name")}),
            format!("grep -rnw '{}' src", str_of("name")),
            Vec::new(),
        ),
        "symbols" => (
            json!({"name": str_of("name"), "match": "exact"}),
            format!("grep -rnw '{}' src", str_of("name")),
            listed(),
        ),
        "outline" => {
            let pattern = if path.ends_with(".md") {
                "^#"
            } else {
                r"^ *(pub[^ ]* )?(async )?(fn|struct|enum|impl|mod|trait|const|static|type) "
            };
            (
                json!({"path": path}),
                format!("grep -nE '{pattern}' {path}"),
                listed(),
            )
        }
        other => panic!("{id}: no op {other}"),
    };
    let (ours, cost) = agent.ask(b, "code", &op, args);
    let theirs = shell(b, wt, &script);
    let shell_cost = Cost::of(&script, SHELL_CALL, &theirs);
    let must = match op.as_str() {
        "search" => rows(&theirs),
        "usages" => rows(&uses(&theirs, &str_of("name"))),
        _ => must,
    };
    Answer {
        ours,
        theirs,
        cost,
        shell: shell_cost,
        must,
    }
}

/// The rows of `grep -rnw NAME` that are uses in code: its comments are none, and the definition is named by its place
/// (`defined at`), not by a row.
fn uses(found: &str, name: &str) -> String {
    found
        .lines()
        .filter(|row| {
            let text = row.splitn(3, ':').nth(2).unwrap_or_default().trim();
            !text.starts_with("//") && !text.contains(&format!("fn {name}"))
        })
        .map(|row| format!("{row}\n"))
        .collect()
}

/// Every question asked of a hub and of the shell: what an answer of ours lacks or an edit of ours leaves otherwise, what
/// costs more than the rules allow, and the table of the means.
fn asked(b: &saman::Blocking) -> (Vec<String>, Vec<String>, String) {
    let root = Root::new(b);
    let (proj, wt, sh) = project(b, &root);
    let mut hub = Hub::start(b, &root, 1);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    c.send(json!({"id": 1, "method": "outside/bind",
        "params": {"kind": "test", "root": proj, "role": "worker"}}));
    let bound = c.answer(1).0;
    assert!(bound["error"].is_null(), "{bound}");
    crate::search_query::base_built(&mut c, &proj, "FOLD_BYTES");
    let mut bridge = Bridge::start_in(b, &root, &proj);
    bridge.handshake(b);
    let mut agent = Agent { bridge, id: 100 };

    let (mut facts, mut over) = (Vec::new(), Vec::new());
    let mut ops: BTreeMap<String, (usize, Cost, Cost)> = BTreeMap::new();
    let mut tasks: BTreeMap<String, (usize, Cost, Cost)> = BTreeMap::new();
    let mut count = 0;
    for line in QUESTIONS.lines().filter(|l| !l.is_empty()) {
        let q: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        count += 1;
        let id = q["id"].as_str().unwrap().to_owned();
        let a = one(b, &mut agent, &wt, &sh, &q, &mut facts);
        let missing: Vec<&String> = a.must.iter().filter(|m| !a.ours.contains(*m)).collect();
        if !missing.is_empty() {
            facts.push(format!("{id}: the answer lacks {missing:?}\n{}", a.ours));
        }
        // the shell's command gives the same facts, or the two are not compared
        let unheard: Vec<&String> = a
            .must
            .iter()
            .filter(|_| q["op"] == "read" || q["op"] == "search")
            .filter(|m| !a.theirs.is_empty() && m.contains(' ') && !a.theirs.contains(*m))
            .collect();
        if !unheard.is_empty() {
            facts.push(format!("{id}: the shell lacks {unheard:?}"));
        }
        let op = q["op"].as_str().unwrap().to_owned();
        let sum = |into: &mut BTreeMap<String, (usize, Cost, Cost)>, key: String| {
            let row = into.entry(key).or_default();
            row.0 += 1;
            row.1.add(a.cost);
            row.2.add(a.shell);
        };
        sum(&mut ops, op);
        match q["task"].as_str() {
            Some(task) => sum(&mut tasks, task.to_owned()),
            None => {
                let (ours, theirs) = (a.cost.total(), a.shell.total());
                let most = match q["reason"].as_str() {
                    Some(reason) => {
                        let (_, times) = REASONS
                            .iter()
                            .find(|(name, _)| *name == reason)
                            .unwrap_or_else(|| panic!("{id}: no reason {reason}"));
                        theirs * times
                    }
                    None => theirs + ALLOWED,
                };
                if ours > most {
                    over.push(format!("{id}: {ours:.0} tokens, the shell {theirs:.0}"));
                }
            }
        }
    }
    assert!(count >= 60, "{count} questions");
    let mut table = String::from("op or task  n  ours  shell  ours x5  shell x5\n");
    for (name, (n, ours, theirs)) in ops.iter().chain(&tasks) {
        let row = format!(
            "{name}  {n}  {:.0}  {:.0}  {:.0}  {:.0}\n",
            ours.total() / *n as f64,
            theirs.total() / *n as f64,
            ours.written() / *n as f64,
            theirs.written() / *n as f64,
        );
        table.push_str(&row);
        for (what, ours, theirs) in [
            ("sum", ours.total(), theirs.total()),
            (
                "sum with the call text five times",
                ours.written(),
                theirs.written(),
            ),
        ] {
            if ours > theirs * limit(name) {
                over.push(format!("{name}: {what} {ours:.0}, the shell {theirs:.0}"));
            }
        }
    }
    hub.end(b);
    (facts, over, table)
}

#[test]
fn each_answer_holds_every_fact_of_the_right_one() {
    saman::entry(|b| {
        let (facts, _, _) = asked(b);
        assert!(
            facts.is_empty(),
            "{} problems\n{}",
            facts.len(),
            facts.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn no_answer_costs_more_than_the_shell_allows() {
    saman::entry(|b| {
        let (_, over, table) = asked(b);
        annall::cli_out(&table).unwrap();
        assert!(
            over.is_empty(),
            "{} problems\n{}\n\n{table}",
            over.len(),
            over.join("\n")
        );
    })
    .unwrap();
}
