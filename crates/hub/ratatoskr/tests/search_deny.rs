//! The personal-notes deny list and the search of a project that is open: a file that the user's list names is in no
//! answer of any search method, from the moment the hub has the list.
//!
//! test-pattern: handshake (C): the hub answers a ping when it is ready, `graph/privacy` answers when the new list is in
//! force, and each question answers from the index (`skuld::wait_until`, whose deadline only bounds a failure).

use crate::support;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use support::{Client, FAILED_AFTER, Hub, Root};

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

/// The files of the project. `den/burrow.rs` is the one that the user's list names later; `den/nest.rs` is beside it.
/// Each one has a definition that another file uses: only such a file is in the map. `quokka_twice` is in the first
/// file alone.
const FILES: &[(&str, &str)] = &[
    (
        "den/burrow.rs",
        "/// Digs.\npub fn quokka_dig() -> u32 {\n    7\n}\n\npub fn quokka_twice() -> u32 {\n    quokka_dig() * 2\n}\n",
    ),
    (
        "den/nest.rs",
        "/// Rests.\npub fn wombat_rest() -> u32 {\n    3\n}\n\npub fn wombat_twice() -> u32 {\n    wombat_rest() * heron_stay()\n}\n",
    ),
    (
        "src/den_open.rs",
        "/// Stays.\npub fn heron_stay() -> u32 {\n    1\n}\n\npub fn heron_twice() -> u32 {\n    heron_stay() * quokka_dig() * wombat_rest()\n}\n",
    ),
    // a use outside `den/`, so the file before it stays in the map when that folder is denied
    (
        "src/stay_long.rs",
        "pub fn heron_long() -> u32 {\n    heron_stay() * 3\n}\n",
    ),
];

/// A project at `<home>/proj` of FILES, and a linked worktree of it with a file of its own under `den/` and one that uses
/// it.
pub(crate) fn project(b: &saman::Blocking, root: &Root) -> (PathBuf, PathBuf) {
    let dir = root.dir.path().join("h/proj");
    eitri::fs::create_dir_all(b, &dir).unwrap();
    git(b, &dir, &["init", "-q"]);
    for (p, text) in FILES {
        let f = dir.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::fs::write(b, f, text).unwrap();
    }
    git(b, &dir, &["add", "-A"]);
    git(b, &dir, &["commit", "-q", "-m", "one"]);
    let wt = root.dir.path().join("h/proj-wt");
    git(
        b,
        &dir,
        &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
    );
    for (p, text) in [
        (
            "den/tunnel.rs",
            "pub fn numbat_run() -> u32 {\n    5\n}\n\npub fn numbat_twice() -> u32 {\n    numbat_run() * 2\n}\n",
        ),
        (
            "src/way.rs",
            "pub fn way_out() -> u32 {\n    numbat_run() + 1\n}\n",
        ),
    ] {
        eitri::fs::write(b, wt.join(p), text).unwrap();
    }
    (dir, wt)
}

pub(crate) fn ready(b: &saman::Blocking, root: &Root) -> (Hub, Client) {
    let mut hub = Hub::start(b, root, 1);
    let socket = root.socket(b);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    (hub, c)
}

/// One client's questions, each with its own id.
pub(crate) struct Asks {
    c: Client,
    id: u64,
}

impl Asks {
    pub(crate) fn new(c: Client) -> Asks {
        Asks { c, id: 100 }
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.c
            .send(json!({"id": self.id, "method": method, "params": params}));
        self.c.answer(self.id).0
    }

    /// Until NAME is a symbol of ROOT's index: its first pass has read the files.
    pub(crate) fn indexed(&mut self, root: &Path, name: &str) {
        skuld::wait_until("the file is in the index", FAILED_AFTER.as_secs(), || {
            let a = self.call("search/symbols", json!({"root": root, "name": name}));
            a["result"]["symbols"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
                .then_some(())
        });
    }

    /// The hub reads the user's lists again; it answers when they are in force.
    pub(crate) fn reload(&mut self) {
        skuld::wait_until("the lists are read again", FAILED_AFTER.as_secs(), || {
            self.call("graph/privacy", json!({"reload": true}))["result"]
                .is_object()
                .then_some(())
        });
    }

    /// The questions whose answer about ROOT shows FILE, a file that defines NAME.
    pub(crate) fn shown_by(&mut self, root: &Path, file: &str, name: &str) -> Vec<String> {
        // each question with the word that shows FILE in its answer: never a word that the question itself says
        let questions = [
            (
                "query",
                "search/query",
                json!({"root": root, "text": name, "scope": "all"}),
                file,
            ),
            (
                "exact",
                "search/query",
                json!({"root": root, "text": name, "mode": "text", "scope": "all"}),
                file,
            ),
            (
                "ignored files too",
                "search/query",
                json!({"root": root, "text": name, "mode": "text", "include_ignored": true, "scope": "all"}),
                file,
            ),
            (
                "symbols",
                "search/symbols",
                json!({"root": root, "name": name}),
                file,
            ),
            (
                "outline",
                "search/outline",
                json!({"root": root, "path": file}),
                name,
            ),
            (
                "map",
                "search/map",
                json!({"root": root, "budget": 4000}),
                file,
            ),
            (
                "usages",
                "search/usages",
                json!({"root": root, "name": name}),
                file,
            ),
            (
                "files",
                "search/files",
                json!({"root": root, "query": "den"}),
                file,
            ),
            (
                "read",
                "search/read",
                json!({"root": root, "path": file}),
                name,
            ),
        ];
        let mut out = Vec::new();
        for (what, method, params, word) in questions {
            let a = self.call(method, params);
            if a["result"].to_string().contains(word) {
                out.push(what.to_string());
            }
        }
        out
    }

    /// Whether a commit of ROOT shows a changed line of NAME.
    pub(crate) fn line_in_history(&mut self, root: &Path, sha: &str, name: &str) -> bool {
        let found = self.call("search/commits", json!({"root": root, "query": name}));
        let one = self.call(
            "search/commit",
            json!({"root": root, "sha": sha, "query": name}),
        );
        found["result"].to_string().contains(name)
            || one["result"]["hunks"].to_string().contains(name)
    }
}

const EVERY: [&str; 9] = [
    "query",
    "exact",
    "ignored files too",
    "symbols",
    "outline",
    "map",
    "usages",
    "files",
    "read",
];

const NONE: [&str; 0] = [];

fn list_file(root: &Root) -> PathBuf {
    root.dir.path().join("h/c/personal-notes-deny.json")
}

/// The user's own list names PATH as a KIND.
pub(crate) fn deny(b: &saman::Blocking, root: &Root, kind: &str, path: &Path) {
    deny_all(b, root, &[(kind, path)]);
}

/// The user's own list has ENTRIES, each a kind and a path.
fn deny_all(b: &saman::Blocking, root: &Root, entries: &[(&str, &Path)]) {
    let file = list_file(root);
    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
    let entries: Vec<Value> = entries
        .iter()
        .map(|(kind, path)| json!({"kind": kind, "path": path}))
        .collect();
    let list = json!({"version": 1, "entries": entries});
    eitri::fs::write(b, file, list.to_string()).unwrap();
}

pub(crate) fn head(b: &saman::Blocking, dir: &Path) -> String {
    let out = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output(b)
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Pattern C. A file that the user's list names while its project is open is in no answer from then on: not of the index,
/// not of the exact scan, not of the change history, and not after a save of it either. Its neighbour stays.
#[test]
fn a_file_denied_while_its_project_is_open_is_in_no_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let sha = head(b, &proj);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), EVERY);
        assert!(asks.line_in_history(&proj, &sha, "quokka_twice"));

        deny(b, &root, "file", &proj.join("den/burrow.rs"));
        asks.reload();
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        assert!(!asks.line_in_history(&proj, &sha, "quokka_twice"));
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), EVERY);

        eitri::fs::write(
            b,
            proj.join("den/burrow.rs"),
            "pub fn quokka_dig() -> u32 {\n    8\n}\n",
        )
        .unwrap();
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A folder that the list names takes every file under it out of the answers, in every checkout of its
/// repository: the folder of a worktree goes from the worktree's answers, its own files too, and from the main checkout's.
/// A file beside the folder stays in both.
#[test]
fn a_folder_of_a_worktree_denied_while_it_is_open_is_in_no_answer_of_it() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        asks.indexed(&wt, "numbat_run");
        assert_eq!(asks.shown_by(&wt, "den/tunnel.rs", "numbat_run"), EVERY);
        assert_eq!(asks.shown_by(&wt, "den/burrow.rs", "quokka_dig"), EVERY);

        deny(b, &root, "folder", &wt.join("den"));
        asks.reload();
        assert_eq!(asks.shown_by(&wt, "den/tunnel.rs", "numbat_run"), NONE);
        assert_eq!(asks.shown_by(&wt, "den/burrow.rs", "quokka_dig"), NONE);
        assert_eq!(asks.shown_by(&wt, "src/den_open.rs", "heron_stay"), EVERY);
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        assert_eq!(asks.shown_by(&proj, "src/den_open.rs", "heron_stay"), EVERY);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A change of the list opens again only a project that it touches: an entry elsewhere ends none, and an entry in
/// the project ends it once, with no question asked.
#[cfg(feature = "test-hooks")]
#[test]
fn a_change_of_the_list_opens_again_only_the_projects_that_it_touches() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        let ended = |asks: &mut Asks| {
            asks.call("__test_projects_ended", json!({}))["result"]["ended"]
                .as_u64()
                .unwrap()
        };
        let before = ended(&mut asks);

        deny(b, &root, "folder", &root.dir.path().join("h/elsewhere"));
        asks.reload();
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), EVERY);
        assert_eq!(ended(&mut asks), before);

        deny(b, &root, "file", &proj.join("den/burrow.rs"));
        asks.reload();
        skuld::wait_until("the project opens again", FAILED_AFTER.as_secs(), || {
            (ended(&mut asks) == before + 1).then_some(())
        });
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        assert_eq!(ended(&mut asks), before + 1);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. An entry added while the hub was down holds for the first answer after its start: the index still has the
/// file's rows of the last run, and no answer shows them.
#[test]
fn a_file_denied_while_the_hub_was_down_is_not_in_its_first_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        hub.end(b);

        deny(b, &root, "file", &proj.join("den/burrow.rs"));
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let a = asks.call(
            "search/symbols",
            json!({"root": proj, "name": "quokka_dig"}),
        );
        assert_eq!(a["result"]["symbols"], json!([]), "{a}");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A project whose root the list refuses leaves nothing on disk: its code index and its change history go, when
/// the entry comes while the hub is down and when it comes while the project is open. Once the entry is gone, the project is
/// indexed as a new one.
#[test]
fn a_project_whose_root_is_denied_leaves_no_index_on_disk() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let sha = head(b, &proj);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        // the index and the history of the project, made: their files
        let made = |asks: &mut Asks| -> Vec<PathBuf> {
            asks.indexed(&proj, "quokka_dig");
            assert!(asks.line_in_history(&proj, &sha, "quokka_twice"));
            let list = asks.call("search/list", json!({}));
            let id = list["result"]["roots"][0]["id"].as_str().unwrap();
            let state = root.dir.path().join("s/drgnx");
            let files: Vec<PathBuf> = ["code", "history"]
                .map(|kind| state.join(format!("{kind}/{id}.db")))
                .into();
            for f in &files {
                assert!(eitri::fs::present(b, f), "{} is not there", f.display());
            }
            files
        };
        let gone = |files: &[PathBuf]| {
            skuld::wait_until("the index is deleted", FAILED_AFTER.as_secs(), || {
                files
                    .iter()
                    .all(|f| !eitri::fs::present(b, f))
                    .then_some(())
            });
        };
        let files = made(&mut asks);
        hub.end(b);

        deny(b, &root, "folder", &proj);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        gone(&files);

        deny_all(b, &root, &[]);
        asks.reload();
        let files = made(&mut asks);
        deny(b, &root, "folder", &proj);
        asks.reload();
        gone(&files);
        let list = asks.call("search/list", json!({}));
        assert_eq!(list["result"]["roots"], json!([]), "{list}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A list that cannot be read shows nothing that it named: nobody knows what the user keeps out, so the search
/// answers with an error that names the list and its problem, until the list is right again. An entry that cannot be read
/// is the same. The search then works again by itself.
#[test]
fn a_list_that_cannot_be_read_shows_no_file_that_it_named() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let named = proj.join("den/burrow.rs");
        deny(b, &root, "file", &named);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "wombat_rest");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);

        for (broken, says) in [
            ("{\"version\": 1, \"entries\": [".to_string(), "not JSON"),
            (
                json!({"version": 1, "entries": [{"kind": "flie", "path": named}]}).to_string(),
                "entry 1: the kind is not file, folder or glob",
            ),
        ] {
            eitri::fs::write(b, list_file(&root), &broken).unwrap();
            asks.reload();
            assert_eq!(
                asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"),
                NONE,
                "{broken}"
            );
            let a = asks.call(
                "search/symbols",
                json!({"root": proj, "name": "wombat_rest"}),
            );
            assert!(
                a["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("personal-notes-deny.json") && m.contains(says)),
                "{broken}: {a}"
            );
        }

        // no reload is asked for: the hub hears of the repair itself
        deny(b, &root, "file", &named);
        asks.indexed(&proj, "wombat_rest");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The list's file goes away while its project is open, as when an editor removes it and writes it new: nothing
/// that it named is shown, and the error says how to go on. The search works again when a file is there, also an empty list,
/// which keeps nothing out.
#[test]
fn a_list_that_goes_away_shows_no_file_that_it_named() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let named = proj.join("den/burrow.rs");
        deny(b, &root, "file", &named);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "wombat_rest");

        eitri::fs::remove_file(b, list_file(&root)).unwrap();
        asks.reload();
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        let a = asks.call(
            "search/symbols",
            json!({"root": proj, "name": "quokka_dig"}),
        );
        let said = a["error"]["message"].as_str().unwrap_or_default();
        for word in [
            "it had 1 entry",
            "empty list",
            "start the hub again",
            "bypass-deny",
        ] {
            assert!(said.contains(word), "{word}: {a}");
        }
        assert!(!said.contains("burrow"), "{a}");

        // no reload is asked for: the hub hears of the new file itself
        deny(b, &root, "file", &named);
        asks.indexed(&proj, "wombat_rest");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);

        eitri::fs::remove_file(b, list_file(&root)).unwrap();
        asks.reload();
        deny_all(b, &root, &[]);
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), EVERY);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The user lets the search go on past a problem of the list: the good entries hold, or the last list without a
/// problem when none can be read, and each answer that shows files says it. It is for the problem that the user saw: a change
/// of the file ends it, and the old mark starts nothing. When the list is right, what it names is not in the first answer.
#[test]
fn a_bypass_keeps_what_it_can_of_the_list_and_ends_with_the_problem() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (burrow, nest) = (proj.join("den/burrow.rs"), proj.join("den/nest.rs"));
        deny(b, &root, "file", &burrow);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "wombat_rest");
        let bypass = |asks: &mut Asks, params: Value| {
            asks.call("search/bypass-deny", params)["result"].clone()
        };

        deny_all(b, &root, &[("file", &burrow), ("flie", &nest)]);
        asks.reload();
        let first = bypass(&mut asks, json!({}));
        assert_eq!(
            (&first["state"], &first["holds"]),
            (&json!("stopped"), &json!("good-entries")),
            "{first}"
        );
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), NONE);
        let on = bypass(&mut asks, json!({"accept": first["mark"]}));
        assert_eq!(on["state"], "bypassed", "{on}");
        asks.indexed(&proj, "wombat_rest");
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), EVERY);
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        for (method, params) in [
            ("search/symbols", json!({"name": "wombat_rest"})),
            ("search/outline", json!({"path": "den/nest.rs"})),
            ("search/why", json!({"path": "den/nest.rs"})),
            ("search/map", json!({})),
            ("search/usages", json!({"name": "wombat_rest"})),
            ("search/files", json!({"query": "den"})),
            ("search/read", json!({"path": "den/nest.rs"})),
            (
                "search/symbol-at",
                json!({"file": "den/nest.rs", "line": 2}),
            ),
            ("search/commits", json!({"query": "wombat_rest"})),
            ("search/commit", json!({"sha": head(b, &proj)})),
        ] {
            let mut params = params;
            params["root"] = json!(proj);
            let a = asks.call(method, params);
            assert!(
                a["result"]["notice"]
                    .as_str()
                    .is_some_and(|n| n.contains("entry 2")),
                "{method}: {a}"
            );
        }

        // another problem: stopped again, and the mark of the first one starts nothing
        eitri::fs::write(b, list_file(&root), "{\"version\": 1, \"entries\": [").unwrap();
        asks.reload();
        let second = bypass(&mut asks, json!({"accept": first["mark"]}));
        assert_eq!(
            (&second["state"], &second["holds"]),
            (&json!("stopped"), &json!("last-whole")),
            "{second}"
        );
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), NONE);
        bypass(&mut asks, json!({"accept": second["mark"]}));
        asks.indexed(&proj, "wombat_rest");
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), EVERY);
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);

        // the list is right, and names a file that the bypass showed
        deny_all(b, &root, &[("file", &burrow), ("file", &nest)]);
        asks.reload();
        let a = asks.call(
            "search/symbols",
            json!({"root": proj, "name": "wombat_rest"}),
        );
        assert_eq!(a["result"]["symbols"], json!([]), "{a}");
        assert!(a["result"].get("notice").is_none(), "{a}");
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), NONE);
        assert_eq!(asks.shown_by(&proj, "src/den_open.rs", "heron_stay"), EVERY);
        assert_eq!(bypass(&mut asks, json!({}))["state"], "in-force");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The user saves the list, and the next question has it: nobody asks the hub to read it, and nothing waits. That
/// holds also while the store of the records is held and the change before it is being applied there: the list in force
/// never waits for a store.
#[test]
fn a_saved_list_is_in_force_for_the_next_question_while_the_store_is_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), EVERY);
        let (burrow, nest) = (proj.join("den/burrow.rs"), proj.join("den/nest.rs"));

        // another process holds the write lock of `work.db` from here on
        let held = urdr::open_fixture(&root.dir.path().join("d/work.db")).unwrap();
        held.execute_batch("begin immediate").unwrap();
        deny(b, &root, "file", &burrow);
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), NONE);
        deny(b, &root, "file", &nest);
        assert_eq!(asks.shown_by(&proj, "den/nest.rs", "wombat_rest"), NONE);
        held.execute_batch("rollback").unwrap();
        drop(held);
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"), EVERY);
        hub.end(b);
    })
    .unwrap();
}
