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
/// How far above the shell (with the folder) one question of no task may be.
const ALLOWED: f64 = 40.0;
/// The call text counts this much in the second sum: the agent writes it.
const WRITTEN: f64 = 5.0;

/// What agents write and these scripts do not: of 49,189 shell lookups of agents in four days of 2026-12, 88 of 100
/// named an absolute path, of 85 characters at the median; the file tools' calls named one of 116 characters.
const SHELL_FOLDER: &str =
    "/work/dev/workspace/organisation/project/.claude/worktrees/feature-name/";
const SHELL_ABSOLUTE: f64 = 0.88;
const TOOL_FOLDER: &str = "/work/dev/workspace/organisation/repositories/project-name/.claude/worktrees/feature-name-long/";

/// The ops and tasks that are still above the shell: (name, the limits of [`ratios`], why, the task). A name that is
/// not here has the limit 1.0. A limit is a value that was measured on 2026-12-29 and 0.01 (the proofs and the folder
/// names differ from run to run): it goes down, and up only where an answer became longer to be safe, or where the
/// same question now costs less on both sides and the shell's side more. So it did with a change of a known text,
/// which needs no read: `edit` and `find-and-change` cost fewer tokens than before and stand further above the shell.
const LIMITS: &[(&str, [f64; 4], &str, &str)] = &[
    ("edit", [1.43, 1.61, 1.21, 1.23], READ_FIRST, CHANGES),
    ("patch", [1.34, 1.25, 1.13, 1.03], ENVELOPE, CHANGES),
    ("replace", [1.74, 1.71, 1.38, 1.28], ENVELOPE, CHANGES),
    ("read", [1.06, 1.16, 1.03, 1.05], ENVELOPE, READS),
    ("search", [1.09, 1.28, 1.0, 1.0], ENVELOPE, READS),
    ("files", [1.33, 1.50, 1.04, 1.06], ENVELOPE, READS),
    ("outline", [1.08, 1.11, 1.03, 1.0], SECTION_ENDS, READS),
    ("symbols", [1.0, 1.25, 1.0, 1.0], ENVELOPE, READS),
    ("usages", [1.10, 1.36, 1.0, 1.04], ENVELOPE, READS),
    (
        "change-in-many-files",
        [1.20, 1.40, 1.06, 1.10],
        ENVELOPE,
        CHANGES,
    ),
    (
        "find-and-change",
        [1.43, 1.59, 1.16, 1.18],
        ENVELOPE,
        CHANGES,
    ),
    ("follow-callers", [1.12, 1.32, 1.03, 1.06], ENVELOPE, READS),
    (
        "read-design-and-module",
        [1.06, 1.12, 1.03, 1.03],
        SECTION_ENDS,
        READS,
    ),
    (
        "repair-compile-error",
        [1.40, 1.57, 1.20, 1.20],
        READ_FIRST,
        CHANGES,
    ),
];

const ENVELOPE: &str =
    "a call is JSON with its op, its args and the worktree; the shell's command is shorter";
const READ_FIRST: &str =
    "the call is longer than sed's, and it carries a proof of the lines that sed does not ask for";
const SECTION_ENDS: &str =
    "a row of a definition or a section says where it ends, which grep does not";
const CHANGES: &str = "bl-vjq66";
const READS: &str = "bl-5ydmm";

/// The questions of no task that are more than [`ALLOWED`] above the shell: (id, how far above, the task). The highest
/// value measured on 2026-12-29 and 8 tokens, because the proofs differ from run to run; it goes down, and up only for
/// a longer proof or a longer answer that is needed to be safe.
const QUESTION_LIMITS: &[(&str, f64, &str)] = &[
    ("o06", 76.0, READS),
    ("e01", 65.0, CHANGES),
    ("e02", 64.0, CHANGES),
    ("e03", 100.0, CHANGES),
    ("e04", 53.0, CHANGES),
    ("e05", 114.0, CHANGES),
];

#[derive(Default, Clone, Copy)]
struct Cost {
    answer: f64,
    call: f64,
}

impl Cost {
    fn of(call: &str, per_call: f64, answer: &str) -> Cost {
        Cost {
            answer: raun::tokens::PER_ANSWER + raun::tokens::of(&steady(answer)),
            call: per_call + raun::tokens::of(&steady(call)),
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

/// The sums of one op or task: ours, the shell with no folder in its paths, the shell as agents write it, and for edits
/// the file tools (a read, then the edit tool).
#[derive(Default, Clone, Copy)]
struct Sums {
    n: usize,
    ours: Cost,
    shell: Cost,
    folder: Cost,
    tool: Cost,
}

/// Ours over the shell: with no folder, with the call text five times; with the folder, and that five times.
fn ratios(s: &Sums) -> [f64; 4] {
    [
        s.ours.total() / s.shell.total(),
        s.ours.written() / s.shell.written(),
        s.ours.total() / s.folder.total(),
        s.ours.written() / s.folder.written(),
    ]
}

/// The cost of the shell's command SCRIPT as agents write it, its folder in its paths.
fn in_folder(script: &str, answer: &str) -> Cost {
    let mut cost = Cost::of(script, SHELL_CALL, answer);
    cost.call += SHELL_ABSOLUTE * raun::tokens::of(SHELL_FOLDER);
    cost
}

/// The cost of the file tools for the edit of the question Q over FILES: for each file a read of the lines that the
/// question reads (else the first ten), then an edit of the old text to the new one, or a write of a new file.
fn file_tools(b: &saman::Blocking, dir: &Path, q: &Value) -> Cost {
    let mut sum = Cost::default();
    let text = |key: &str| q["tool"][key].as_str().unwrap_or_default().to_owned();
    for file in q["files"].as_array().unwrap() {
        let file = file.as_str().unwrap();
        let path = format!("{TOOL_FOLDER}{file}");
        if q["tool"]["create"] == json!(true) {
            let call = json!({"file_path": path, "content": text("new")}).to_string();
            let answer = format!("File created successfully at: {path}");
            sum.add(Cost::of(&call, SHELL_CALL, &answer));
            continue;
        }
        // the file tools edit only what they read: the lines are those of the read, or the ones that `tool` names
        let lines = q["tool"]["lines"]
            .as_str()
            .or(q["read"]["lines"].as_str())
            .unwrap_or("1-10");
        let (from, to) = lines.split_once('-').unwrap();
        let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
        let call = json!({"file_path": path, "offset": from, "limit": to + 1 - from}).to_string();
        let shown: String = eitri::read_string(b, &dir.join(file), 1 << 20)
            .unwrap()
            .lines()
            .zip(1..)
            .skip(from - 1)
            .take(to + 1 - from)
            .map(|(line, n)| format!("{n}\t{line}\n"))
            .collect();
        sum.add(Cost::of(&call, SHELL_CALL, &shown));
        let call = json!({"file_path": path, "old_string": text("old"), "new_string": text("new")})
            .to_string();
        let answer = format!("The file {path} has been updated successfully.");
        sum.add(Cost::of(&call, SHELL_CALL, &answer));
    }
    sum
}

/// The code of every short proof as it is counted: a proof is of the path of a temporary folder, and the tokens of
/// random characters differ from run to run. This one counts as the mean of random codes does, about 7 tokens.
const STEADY: &str = "kq9md37vwtz5";

/// TEXT with [`STEADY`] in place of each short proof, which is the word after `@A-B `.
fn steady(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let (before, from) = rest.split_at(at + 1);
        out.push_str(before);
        let range = from.len()
            - from
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '-')
                .len();
        out.push_str(&from[..range]);
        rest = &from[range..];
        if let Some(code) = rest.strip_prefix(' ') {
            let len = code
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(code.len());
            if range > 0 && len == STEADY.len() {
                out.push(' ');
                out.push_str(STEADY);
                rest = &code[len..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The facts of MUST that ANSWER lacks.
fn missing<'a>(answer: &str, must: &'a [String]) -> Vec<&'a String> {
    must.iter().filter(|m| !answer.contains(*m)).collect()
}

/// The check of the check: ANSWER without the line that holds its longest fact of MUST that stands on one line only
/// must be refused. A fact that stands on two lines is not tried: the comparator of its op is (see `one`).
fn a_fact_taken_out_is_refused(answer: &str, must: &[String]) -> bool {
    let once = |fact: &&String| answer.lines().filter(|l| l.contains(fact.as_str())).count() == 1;
    let Some(fact) = must
        .iter()
        .filter(|m| !m.is_empty())
        .filter(once)
        .max_by_key(|m| m.len())
    else {
        return true;
    };
    let without: Vec<&str> = answer
        .lines()
        .filter(|line| !line.contains(fact.as_str()))
        .collect();
    !missing(&without.join("\n"), must).is_empty()
}

/// A hit: its file, its line and the line's text.
type Hit = (String, u32, String);

/// `LINE:text` as LINE and text.
fn numbered(row: &str) -> Option<(u32, &str)> {
    let (line, text) = row.split_once(':')?;
    Some((line.parse().ok()?, text))
}

/// The hits of an answer of ours: each `LINE:text` row under the path line of its file.
fn hits_of(answer: &str) -> Vec<Hit> {
    let mut path = "";
    let mut hits = Vec::new();
    for row in answer.lines() {
        match numbered(row) {
            Some((line, text)) => hits.push((path.to_owned(), line, text.to_owned())),
            None if !row.contains(' ') && row.contains('.') => path = row,
            None => {}
        }
    }
    hits.sort();
    hits
}

/// The hits of `grep -rn`, with no leading `./`.
fn grep_hits(found: &str) -> Vec<Hit> {
    let mut hits: Vec<Hit> = found
        .lines()
        .filter_map(|row| {
            let (path, rest) = row.split_once(':')?;
            let (line, text) = numbered(rest)?;
            let path = path.trim_start_matches("./");
            Some((path.to_owned(), line, text.trim().to_owned()))
        })
        .collect();
    hits.sort();
    hits
}

/// The hits of the shell that ours does not give as they are, and the ones of ours that the shell does not have. Behind
/// its text a row of ours may say more, two spaces away; a line that ours cuts holds `…`.
fn hits_differ(ours: &[Hit], theirs: &[Hit]) -> Vec<String> {
    let same = |a: &Hit, b: &Hit| {
        let cut = a.2.split("  ").next().unwrap_or_default().trim_matches('…');
        a.0 == b.0
            && a.1 == b.1
            && (a.2 == b.2
                || a.2.strip_prefix(&b.2).is_some_and(|r| r.starts_with("  "))
                || a.2.contains('…') && b.2.contains(cut))
    };
    let not_in = |a: &[Hit], b: &[Hit], swap: bool| -> Vec<String> {
        a.iter()
            .filter(|x| !b.iter().any(|y| if swap { same(y, x) } else { same(x, y) }))
            .map(|x| format!("{}:{}:{}", x.0, x.1, x.2))
            .collect()
    };
    let lacks = not_in(theirs, ours, true).into_iter();
    let adds = not_in(ours, theirs, false).into_iter();
    lacks
        .map(|x| format!("lacks {x}"))
        .chain(adds.map(|x| format!("adds {x}")))
        .collect()
}

/// The rows that an outline of FILE (at PATH) owes for the rows FOUND of the shell's grep: `A-B`, and the name.
fn outline_rows(path: &str, file: &str, found: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = file.lines().collect();
    let level = |line: &str| line.len() - line.trim_start_matches('#').len();
    found
        .lines()
        .filter_map(numbered)
        .filter_map(|(start, text)| {
            let at = start as usize - 1;
            let indent = &text[..text.len() - text.trim_start().len()];
            // The outline does not look into a macro's body (`thread_local!`), so it owes no row for what stands there.
            let inside = lines[..at]
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty() && l.len() - l.trim_start().len() < indent.len());
            if !path.ends_with(".md") && inside.is_some_and(|l| l.ends_with("! {")) {
                return None;
            }
            let text = text.trim();
            let (end, name) = if path.ends_with(".md") {
                let next = lines[at + 1..]
                    .iter()
                    .position(|l| level(l) > 0 && level(l) <= level(text) && l.contains("# "));
                (next.map_or(lines.len(), |n| at + 1 + n), text.to_owned())
            } else {
                let mut words = text
                    .split_whitespace()
                    .skip_while(|w| w.starts_with("pub") || *w == "async");
                let mut kind = words.next()?;
                let mut word = words.next()?;
                if kind == "const" && word == "fn" {
                    (kind, word) = (word, words.next()?);
                }
                let name = word
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()?;
                let closes: &[char] = match kind {
                    "const" | "static" | "type" => &[';'],
                    _ => &['}'],
                };
                let end = if text.ends_with(';') || text.ends_with('}') {
                    at + 1
                } else if closes == [';'] {
                    at + 1 + lines[at..].iter().position(|l| l.ends_with(';'))?
                } else {
                    let close = format!("{indent}}}");
                    at + 2 + lines[at + 1..].iter().position(|l| l.starts_with(&close))?
                };
                (end, name.to_owned())
            };
            // A definition of one line stands with its line, not with a range.
            let range = if end == start as usize {
                format!("{start} ")
            } else {
                format!("{start}-{end} ")
            };
            Some((range, name))
        })
        .collect()
}

/// The rows of ROWS that no line of ANSWER gives.
fn rows_lacked(answer: &str, rows: &[(String, String)]) -> Vec<String> {
    rows.iter()
        .filter(|(range, name)| {
            !answer
                .lines()
                .any(|l| l.trim_start().starts_with(range.as_str()) && l.contains(name.as_str()))
        })
        .map(|(range, name)| format!("{range}{name}"))
        .collect()
}

/// Why ANSWER to a change does not say where FILE changed from BEFORE to AFTER: a range that holds the new lines, and,
/// where their count is another one, the lines that were there.
fn place_unsaid(answer: &str, file: &str, before: &str, after: &str) -> Option<String> {
    let (old, new): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (first, last) = (head + 1, new.len() - tail);
    let said = answer.split(&format!("{file}@")).skip(1).any(|rest| {
        let range = rest.split(' ').next().unwrap_or_default();
        let (a, b) = range.split_once('-').unwrap_or((range, range));
        let held = |a: usize, b: usize| a <= first && b >= last;
        matches!((a.parse(), b.parse()), (Ok(a), Ok(b)) if held(a, b))
    });
    if !said {
        return Some(format!(
            "{file}: no range that holds the new lines {first}-{last}"
        ));
    }
    (old.len() != new.len() && old.len() - tail > head && !answer.contains("(was "))
        .then(|| format!("{file}: the lines that were replaced are not said"))
}

/// The words of TEXT that are WORD.
fn words_of(text: &str, word: &str) -> usize {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| *w == word)
        .count()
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
    let [wt, sh] = [OURS, "sh"].map(|name| {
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
        args["worktree"] = json!(OURS);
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

/// The name of our worktree: as long as a worktree's name is.
const OURS: &str = "tools-cheaper";

struct Answer {
    ours: String,
    cost: Cost,
    shell: Cost,
    folder: Cost,
    tool: Cost,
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
        let mut folder_cost = Cost::default();
        let tool_cost = file_tools(b, sh, q);
        // what a text change needs before it: a search that shows the text
        if let Some(find) = q.get("find") {
            let (_, asked) = agent.ask(b, "code", "search", json!({"text": find["word"]}));
            cost.add(asked);
            let script = find["script"].as_str().unwrap();
            let out = shell(b, sh, script);
            shell_cost.add(Cost::of(script, SHELL_CALL, &out));
            folder_cost.add(in_folder(script, &out));
        }
        // the lines that a change with a proof needs: a read, on both sides
        if let Some(read) = q.get("read") {
            let path = read["path"].as_str().unwrap();
            let lines = read["lines"].as_str().unwrap();
            let (text, asked) = agent.ask(
                b,
                "code",
                "read",
                json!({"path": format!("{path}:{lines}")}),
            );
            cost.add(asked);
            let script = format!("sed -n '{}p' {path}", lines.replace('-', ","));
            let out = shell(b, sh, &script);
            shell_cost.add(Cost::of(&script, SHELL_CALL, &out));
            folder_cost.add(in_folder(&script, &out));
            let at = at_of(path, &text);
            for c in change["changes"].as_array_mut().unwrap() {
                c["at"] = json!(at);
            }
        }
        // the flat form of one change writes with no `commit`
        if change.get("path").is_none() {
            change["commit"] = json!(true);
        }
        let change_op = q["change_op"].as_str().unwrap_or("edit");
        let before: Vec<String> = q["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let file = wt.join(f.as_str().unwrap());
                eitri::read_string(b, &file, 1 << 20).unwrap_or_default()
            })
            .collect();
        let (ours, asked) = agent.ask(b, "change", change_op, change);
        cost.add(asked);
        let script = str_of("shell");
        let theirs = shell(b, sh, &script);
        shell_cost.add(Cost::of(&script, SHELL_CALL, &theirs));
        folder_cost.add(in_folder(&script, &theirs));
        let read = |dir: &Path, file: &str| {
            eitri::read_string(b, &dir.join(file), 1 << 20).unwrap_or_default()
        };
        for file in q["files"].as_array().unwrap() {
            let file = file.as_str().unwrap();
            if read(wt, file) != read(sh, file) {
                problems.push(format!(
                    "{id}: {file} is not as the shell leaves it\n{ours}"
                ));
            }
        }
        let mut must = Vec::new();
        for (file, before) in q["files"].as_array().unwrap().iter().zip(&before) {
            let file = file.as_str().unwrap();
            must.push(file.to_owned());
            let unsaid = match change_op {
                "replace" => {
                    let n = words_of(before, q["change"]["old"].as_str().unwrap_or_default());
                    let said = format!("{n} matches replaced: {file}");
                    (!ours.contains(&said)).then(|| format!("no `{said}`"))
                }
                _ => place_unsaid(&ours, file, before, &read(wt, file)),
            };
            if let Some(why) = unsaid {
                problems.push(format!("{id}: {why}\n{ours}"));
            }
        }
        return Answer {
            ours,
            cost,
            shell: shell_cost,
            folder: folder_cost,
            tool: tool_cost,
            must,
        };
    }
    let (args, script, must) = match op.as_str() {
        "read" => {
            let lines = str_of("lines");
            let (from, to) = lines.split_once('-').unwrap();
            (
                json!({"path": format!("{path}:{lines}")}),
                format!("sed -n '{from},{to}p' {path}"),
                Vec::new(),
            )
        }
        "search" => (
            json!({"text": str_of("word")}),
            format!("grep -rnF '{}' src docs settings.toml", str_of("word")),
            Vec::new(),
        ),
        "files" => (
            json!({"query": str_of("word")}),
            format!("find . -name '*{}*'", str_of("word")),
            listed(),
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
    let folder_cost = in_folder(&script, &theirs);
    let wrong_of = |answer: &str| match op.as_str() {
        "read" => {
            let lines = str_of("lines");
            let (from, to) = lines.split_once('-').unwrap();
            let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
            let file = eitri::read_string(b, &wt.join(&path), 1 << 20).unwrap();
            let end = format!("@{from}-{} ", to.min(file.lines().count()));
            match answer.strip_prefix(theirs.as_str()) {
                Some(rest) if rest.starts_with(&end) => Vec::new(),
                _ => vec![format!("not the shell's text and then `{end}`")],
            }
        }
        "search" => hits_differ(&hits_of(answer), &grep_hits(&theirs)),
        "usages" => hits_differ(
            &hits_of(answer),
            &grep_hits(&uses(&theirs, &str_of("name"))),
        ),
        "outline" => {
            let file = eitri::read_string(b, &wt.join(&path), 1 << 20).unwrap();
            let rows = outline_rows(&path, &file, &theirs);
            assert!(!rows.is_empty(), "{id}: the shell has no rows");
            rows_lacked(answer, &rows)
        }
        _ => Vec::new(),
    };
    let wrong = wrong_of(&ours);
    if !wrong.is_empty() {
        problems.push(format!("{id}: {wrong:?}\n{ours}"));
    } else if matches!(op.as_str(), "read" | "search" | "usages" | "outline") {
        let rows: Vec<&str> = ours.lines().collect();
        let refused = (0..rows.len()).any(|out| {
            let mut without = rows.clone();
            without.remove(out);
            !wrong_of(&without.join("\n")).is_empty()
        });
        if !refused {
            problems.push(format!(
                "{id}: an answer with a line taken out passes\n{ours}"
            ));
        }
    }
    Answer {
        ours,
        cost,
        shell: shell_cost,
        folder: folder_cost,
        tool: Cost::default(),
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
    // the questions are asked in the worktree: its own first rows are made too
    crate::search_query::base_built(&mut c, &wt, "FOLD_BYTES");
    let mut bridge = Bridge::start_in(b, &root, &proj);
    bridge.handshake(b);
    let mut agent = Agent { bridge, id: 100 };

    let (mut facts, mut over) = (Vec::new(), Vec::new());
    let mut ops: BTreeMap<String, Sums> = BTreeMap::new();
    let mut tasks: BTreeMap<String, Sums> = BTreeMap::new();
    let mut count = 0;
    for line in QUESTIONS.lines().filter(|l| !l.is_empty()) {
        let q: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        count += 1;
        let id = q["id"].as_str().unwrap().to_owned();
        let a = one(b, &mut agent, &wt, &sh, &q, &mut facts);
        let lacks = missing(&a.ours, &a.must);
        if !lacks.is_empty() {
            facts.push(format!("{id}: the answer lacks {lacks:?}\n{}", a.ours));
        }
        let op = q["op"].as_str().unwrap().to_owned();
        if !a.must.is_empty() && !a_fact_taken_out_is_refused(&a.ours, &a.must) {
            facts.push(format!(
                "{id}: an answer with a fact taken out passes\n{}",
                a.ours
            ));
        }
        let sum = |into: &mut BTreeMap<String, Sums>, key: String| {
            let row = into.entry(key).or_default();
            row.n += 1;
            row.ours.add(a.cost);
            row.shell.add(a.shell);
            row.folder.add(a.folder);
            row.tool.add(a.tool);
        };
        sum(&mut ops, op);
        match q["task"].as_str() {
            Some(task) => sum(&mut tasks, task.to_owned()),
            None => {
                let (ours, theirs) = (a.cost.total(), a.folder.total());
                let allowed = QUESTION_LIMITS
                    .iter()
                    .find(|(of, ..)| *of == id)
                    .map_or(ALLOWED, |(_, above, _)| *above);
                if ours > theirs + allowed {
                    over.push(format!(
                        "{id}: {ours:.0} tokens, the shell {theirs:.0}\n{}",
                        a.ours
                    ));
                }
            }
        }
    }
    assert!(count >= 60, "{count} questions");
    let mut table = String::from(
        "op or task  n  ours  shell  shell+folder  file-tools | x5: ours  shell  shell+folder  file-tools\n",
    );
    for (name, s) in ops.iter().chain(&tasks) {
        let mean = |v: f64| v / s.n as f64;
        table.push_str(&format!(
            "{name}  {}  {:.0}  {:.0}  {:.0}  {:.0} | {:.0}  {:.0}  {:.0}  {:.0}  ratios {:.3?}\n",
            s.n,
            mean(s.ours.total()),
            mean(s.shell.total()),
            mean(s.folder.total()),
            mean(s.tool.total()),
            mean(s.ours.written()),
            mean(s.shell.written()),
            mean(s.folder.written()),
            mean(s.tool.written()),
            ratios(s),
        ));
        let limits = LIMITS
            .iter()
            .find(|(of, ..)| of == name)
            .map_or([1.0; 4], |(_, limits, ..)| *limits);
        if ratios(s).iter().zip(limits).any(|(is, most)| *is > most) {
            over.push(format!(
                "{name}: {:.3?} of the shell, the limits {limits:?}",
                ratios(s)
            ));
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
