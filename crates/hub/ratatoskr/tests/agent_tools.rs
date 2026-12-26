//! The whole path of one change by an outside agent, through the bridge that the agent's client starts: it finds the code
//! by meaning, changes five places in three files in one call, checks, commits, and finds the new text with both searches.
//! The row counts its calls and bytes beside the same change with plain reads and edits.
//! The bridge is that of [`crate::control`], so the row needs the test hooks.
#![cfg(feature = "test-hooks")]

use crate::control::{Bridge, tool_text};
use crate::support::{Client, FAILED_AFTER, Hub, Root, wait_with_hub};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// How long the built-in model has for the vectors of this project.
const SETTLED_AFTER: u64 = 120;

const OLD: &str = "MAX_ATTEMPTS";
const NEW: &str = "RETRY_LIMIT";

/// The question that an agent asks before it knows any name.
const QUESTION: &str = "how many times is a failed request tried again before the client gives up";

/// The heads of the three files that hold the five places.
const HEADS: [(&str, &str); 3] = [
    (
        "src/retry.rs",
        "/// How many times a failed request is tried again before the client gives up.\n\
         pub const MAX_ATTEMPTS: u32 = 3;\n\n\
         /// Sends a request again until it succeeds or the client gives up.\n\
         pub fn with_retries(mut send: impl FnMut() -> bool) -> bool {\n    \
             (0..MAX_ATTEMPTS).any(|_| send())\n\
         }\n",
    ),
    (
        "src/client.rs",
        "use crate::retry::MAX_ATTEMPTS;\n\n\
         /// The words for the log when the client gives up.\n\
         pub fn gave_up() -> String {\n    \
             format!(\"no answer after {} tries\", MAX_ATTEMPTS)\n\
         }\n",
    ),
    (
        "src/status.rs",
        "/// The share of the tries that are used.\n\
         pub fn used(n: u32) -> f32 {\n    \
             n as f32 / crate::retry::MAX_ATTEMPTS as f32\n\
         }\n",
    ),
];

/// A file of the size that a real module has: its head, and functions that the change does not touch.
fn body(head: &str, part: &str) -> String {
    let mut text = head.to_owned();
    for i in 0..10 {
        text.push_str(&format!(
            "\n/// Adds the weight of {part} field {i} to a total.\n\
             pub fn {part}_field_{i}(total: u32) -> u32 {{\n    \
                 total.wrapping_add({i})\n\
             }}\n"
        ));
    }
    text
}

fn disk(b: &saman::Blocking, proj: &Path, path: &str) -> String {
    eitri::read_string(b, &proj.join(path), 1 << 20).unwrap()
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

fn project(b: &saman::Blocking, root: &Root) -> (PathBuf, Vec<(&'static str, String)>) {
    let dir = root.dir.path().join("h/p");
    eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
    git(b, &dir, &["init", "-q"]);
    git(b, &dir, &["config", "user.name", "t"]);
    git(b, &dir, &["config", "user.email", "t@example.invalid"]);
    let files: Vec<(&str, String)> = HEADS
        .iter()
        .map(|(path, head)| {
            let part = path.trim_start_matches("src/").trim_end_matches(".rs");
            (*path, body(head, part))
        })
        .collect();
    for (path, text) in &files {
        eitri::fs::write(b, dir.join(path), text).unwrap();
    }
    git(b, &dir, &["add", "-A"]);
    git(b, &dir, &["commit", "-q", "-m", "one"]);
    (dir, files)
}

fn call(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": method, "params": params}));
    c.answer(id).0
}

/// The calls of one way to make the change, with the bytes that go out (the arguments) and come back (the answers).
#[derive(Default, Debug)]
struct Cost {
    calls: usize,
    sent: usize,
    answered: usize,
}

impl Cost {
    fn add(&mut self, args: &Value, answer: &str) {
        self.calls += 1;
        self.sent += args.to_string().len();
        self.answered += answer.len();
    }
}

struct Agent {
    bridge: Bridge,
    id: u64,
    cost: Cost,
}

impl Agent {
    fn ask(&mut self, b: &saman::Blocking, tool: &str, args: Value) -> String {
        self.id += 1;
        self.bridge.send(
            json!({"jsonrpc": "2.0", "id": self.id, "method": "tools/call",
            "params": {"name": tool, "arguments": args.clone()}}),
        );
        let answer = self
            .bridge
            .answer(b, self.id, FAILED_AFTER)
            .unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        let text = tool_text(&answer);
        assert_ne!(answer["result"]["isError"], json!(true), "{args}: {text}");
        assert!(answer["error"].is_null(), "{args}: {answer}");
        self.cost.add(&args, &text);
        text
    }
}

/// The lines of FILES that hold OLD, as (path, line number from 1, line).
fn places(files: &[(&'static str, String)]) -> Vec<(&'static str, usize, String)> {
    files
        .iter()
        .flat_map(|(path, text)| {
            text.lines()
                .enumerate()
                .filter(|(_, l)| l.contains(OLD))
                .map(|(i, l)| (*path, i + 1, l.to_owned()))
        })
        .collect()
}

/// The same change with the tools of a plain client: one search of the lines, a read of each file (an edit needs one), one
/// edit for each file (all its places at once), then the check and the commit.
fn plain(files: &[(&'static str, String)]) -> Cost {
    let mut cost = Cost::default();
    let found: String = places(files)
        .iter()
        .map(|(p, n, l)| format!("{p}:{n}:{l}\n"))
        .collect();
    cost.add(&json!({"pattern": OLD, "output_mode": "content"}), &found);
    for (path, text) in files {
        let read: String = text
            .lines()
            .enumerate()
            .map(|(i, l)| format!("{}\t{l}\n", i + 1))
            .collect();
        cost.add(&json!({"file_path": path}), &read);
        cost.add(
            &json!({"file_path": path, "old_string": OLD, "new_string": NEW, "replace_all": true}),
            &format!("The file {path} has been updated. All occurrences were replaced."),
        );
    }
    cost.add(&json!({"command": "cargo check"}), "no problems\n");
    cost.add(
        &json!({"command": "git commit -am 'rename the retry limit'"}),
        "3 files changed, 5 insertions(+), 5 deletions(-)\n",
    );
    cost
}

#[test]
fn an_agent_finds_changes_and_commits_five_places_in_five_calls() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, files) = project(b, &root);
        let mut hub = Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.import_builtin(800);
        // an import that is slow on a machine says which part was: one log line for each phase, with its ms
        skuld::wait_until("the import's phases are in the log", 10, || {
            let log = root.logs(b);
            ["sum-source", "place", "installed"]
                .iter()
                .all(|p| log.contains(&format!("\"phase\":\"{p}\"")))
                .then_some(())
        });
        let bound = call(
            &mut c,
            1,
            "outside/bind",
            json!({"kind": "test", "root": proj, "role": "worker"}),
        );
        assert!(bound["error"].is_null(), "{bound}");
        let started = call(&mut c, 2, "search/index", json!({"root": proj}));
        assert_eq!(started["result"]["started"], true, "{started}");
        let mut id = 10;
        wait_with_hub(
            &hub,
            b,
            "every chunk has its vector",
            SETTLED_AFTER,
            |last| {
                id += 1;
                let s = call(&mut c, id, "search/status", json!({"root": proj}))["result"].clone();
                *last = s.to_string();
                (s["lag"]["chunks_behind"] == 0
                    && s["lag"]["chunks_total"].as_u64() > Some(0)
                    && s["tier2"] == "idle")
                    .then_some(())
            },
        );

        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let mut agent = Agent {
            bridge,
            id: 100,
            cost: Cost::default(),
        };
        // 1. by meaning: the agent knows no name yet
        let found = agent.ask(
            b,
            "code",
            json!({"op": "search", "args": {"query": QUESTION}}),
        );
        assert!(found.contains("src/retry.rs"), "{found}");
        // 2. every place of the name
        let lines = agent.ask(
            b,
            "code",
            json!({"op": "search", "args": {"query": OLD, "mode": "text"}}),
        );
        let places = places(&files);
        assert_eq!(places.len(), 5);
        for (path, line, _) in &places {
            assert!(
                lines.contains(&format!("{path}:{line}")),
                "{path}:{line}: {lines}"
            );
        }
        // 3. five places in three files in one call: each place as the search showed it, which is its proof
        let shown: Vec<&str> = places
            .iter()
            .map(|(path, line, _)| {
                let at = lines
                    .find(&format!("{path}:{line}@"))
                    .unwrap_or_else(|| panic!("{path}:{line}: {lines}"));
                let rest = &lines[at..];
                rest.split(char::is_whitespace)
                    .next()
                    .unwrap_or(rest)
                    .trim_end_matches(':')
            })
            .collect();
        let edited = agent.ask(
            b,
            "change",
            json!({"op": "replace", "args": {"old": OLD, "new": NEW, "word": true, "handles": shown}}),
        );
        assert!(edited.contains("replaced 5 matches in 3 files"), "{edited}");
        for (path, text) in &files {
            assert_eq!(
                disk(b, &proj, path),
                *text,
                "the disk is not written before the commit"
            );
        }
        // a ranked answer gives no old text of a changed file, and names each such file (not a step of the change)
        let before = agent.cost.calls;
        let (sent, answered) = (agent.cost.sent, agent.cost.answered);
        let ranked = agent.ask(
            b,
            "code",
            json!({"op": "search", "args": {"query": QUESTION}}),
        );
        assert!(!ranked.contains(OLD), "{ranked}");
        assert!(ranked.contains("not ranked"), "{ranked}");
        for (path, _) in &files {
            assert!(ranked.contains(path), "{path}: {ranked}");
        }
        agent.cost = Cost {
            calls: before,
            sent,
            answered,
        };
        // 4. and 5.
        let checked = agent.ask(b, "tx", json!({"op": "check"}));
        let token = checked
            .lines()
            .find_map(|l| l.strip_prefix("token: "))
            .unwrap_or_else(|| panic!("{checked}"))
            .to_owned();
        let done = agent.ask(
            b,
            "tx",
            json!({"op": "commit", "args": {"token": token, "message": "rename the retry limit"}}),
        );
        assert!(done.starts_with("committed 3 files"), "{done}");
        let ours = std::mem::take(&mut agent.cost);
        for (path, text) in &files {
            assert_eq!(disk(b, &proj, path), text.replace(OLD, NEW));
        }
        // both searches find the new text: the exact one at once, the ranked one when the index has it
        let after = agent.ask(
            b,
            "code",
            json!({"op": "search", "args": {"query": NEW, "mode": "text"}}),
        );
        for (path, line, _) in &places {
            assert!(
                after.contains(&format!("{path}:{line}")),
                "{path}:{line}: {after}"
            );
        }
        wait_with_hub(
            &hub,
            b,
            "a ranked answer gives the new text",
            SETTLED_AFTER,
            |last| {
                let ranked = agent.ask(
                    b,
                    "code",
                    json!({"op": "search", "args": {"query": QUESTION}}),
                );
                last.clone_from(&ranked);
                (ranked.contains("src/retry.rs")
                    && ranked.contains(NEW)
                    && !ranked.contains("not ranked"))
                .then_some(())
            },
        );
        // the plain way reads much more: each file whole, before its edit
        let plain = plain(&files);
        let figures = format!("ours {ours:?}; plain {plain:?}");
        assert_eq!((ours.calls, plain.calls), (5, 9), "{figures}");
        // each place that an answer shows carries its handle with the window of its lines
        assert!(ours.answered < 2300, "{figures}");
        assert!(
            (ours.sent + ours.answered) * 2 < plain.sent + plain.answered,
            "{figures}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// A comment that holds the name and must stay: a rename that changes it changed a wrong place.
const DECOY: &str = "// MAX_ATTEMPTS was 5 before the May incident: this note stays.\n";

/// The output of the shell SCRIPT in DIR, and its cost as one call of a shell tool.
fn shell(b: &saman::Blocking, dir: &Path, cost: &mut Cost, script: &str) -> String {
    let out = holl::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .output(b)
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    cost.add(&json!({"command": script}), &text);
    text
}

/// [`project`] with the decoy at the top of `src/status.rs`, committed.
fn project_with_decoy(b: &saman::Blocking, root: &Root) -> (PathBuf, Vec<(&'static str, String)>) {
    let (dir, mut files) = project(b, root);
    let (path, text) = &mut files[2];
    text.insert_str(0, DECOY);
    eitri::fs::write(b, dir.join(*path), &*text).unwrap();
    git(b, &dir, &["commit", "-q", "-am", "two"]);
    (dir, files)
}

/// The rename of a name in five places of three files, with a decoy that must stay: a search, one `change replace`, a check
/// and a commit, beside `grep`, `sed`, a look at the diff, the repair of the decoy and a commit.
#[test]
fn a_replace_renames_five_places_in_four_calls_and_leaves_the_decoy() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, files) = project_with_decoy(b, &root);
        let mut hub = Hub::start(b, &root, 1);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let bound = call(
            &mut c,
            1,
            "outside/bind",
            json!({"kind": "test", "root": proj, "role": "worker"}),
        );
        assert!(bound["error"].is_null(), "{bound}");
        // a search before the first pass has ended says that it cannot know; the calls that are counted come after it
        crate::search_query::base_built(&mut c, &proj, OLD);
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let mut agent = Agent {
            bridge,
            id: 100,
            cost: Cost::default(),
        };
        let lines = agent.ask(
            b,
            "code",
            json!({"op": "search", "args": {"query": OLD, "mode": "text"}}),
        );
        let wanted: Vec<String> = places(&files)
            .iter()
            .filter(|(_, _, line)| !line.starts_with("//"))
            .map(|(path, line, _)| format!("{path}:{line}"))
            .collect();
        assert_eq!(wanted.len(), 5);
        // each place as the search shows it, with the hash of its line
        let shown: Vec<&str> = wanted
            .iter()
            .map(|place| {
                lines
                    .lines()
                    .find(|l| l.starts_with(&format!("{place}@")))
                    .and_then(|l| l.split_once(": "))
                    .unwrap_or_else(|| panic!("{place}: {lines}"))
                    .0
            })
            .collect();
        for (place, shown) in wanted.iter().zip(&shown) {
            // `@`, the hash of the line, and the window: `.`, its size, `.` and 16 characters
            assert_eq!(shown.len(), place.len() + 26, "{shown}");
        }
        let replaced = agent.ask(
            b,
            "change",
            json!({"op": "replace", "args": {"handles": shown, "old": OLD, "new": NEW, "word": true}}),
        );
        assert!(
            replaced.starts_with("replaced 5 matches in 3 files"),
            "{replaced}"
        );
        let checked = agent.ask(b, "tx", json!({"op": "check"}));
        let token = checked
            .lines()
            .find_map(|l| l.strip_prefix("token: "))
            .unwrap_or_else(|| panic!("{checked}"))
            .to_owned();
        let done = agent.ask(
            b,
            "tx",
            json!({"op": "commit", "args": {"token": token, "message": "rename the retry limit"}}),
        );
        assert!(done.starts_with("committed 3 files"), "{done}");
        let ours = std::mem::take(&mut agent.cost);
        for (path, text) in &files {
            let want = text
                .replace(OLD, NEW)
                .replace(&DECOY.replace(OLD, NEW), DECOY);
            assert_eq!(disk(b, &proj, path), want, "{path}");
        }

        // the same with a shell, on the files as they were
        git(b, &proj, &["reset", "-q", "--hard", "HEAD~1"]);
        let mut sed = Cost::default();
        shell(b, &proj, &mut sed, "grep -rn MAX_ATTEMPTS src");
        shell(
            b,
            &proj,
            &mut sed,
            "sed -i 's/\\bMAX_ATTEMPTS\\b/RETRY_LIMIT/g' src/retry.rs src/client.rs src/status.rs",
        );
        let diff = shell(b, &proj, &mut sed, "git diff");
        let wrong = diff
            .lines()
            .filter(|l| l.starts_with("+//") && l.contains(NEW))
            .count();
        assert_eq!(wrong, 1, "{diff}");
        shell(
            b,
            &proj,
            &mut sed,
            "sed -i '1s/RETRY_LIMIT/MAX_ATTEMPTS/' src/status.rs",
        );
        shell(b, &proj, &mut sed, "git commit -am 'rename the retry limit'");

        let figures = format!("ours {ours:?}; sed {sed:?}");
        assert_eq!((ours.calls, sed.calls), (4, 5), "{figures}");
        // ours carries a handle of 26 characters for each place and each hit; the shell changed the comment too, and only
        // its diff showed it
        assert!(ours.answered < sed.answered, "{figures}");
        assert!(
            ours.sent + ours.answered < sed.sent + sed.answered,
            "{figures}"
        );
        hub.end(b);
    })
    .unwrap();
}
