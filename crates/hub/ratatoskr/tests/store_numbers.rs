//! The stores in numbered folders, against the real binary: the hub, its two processes and the commands use the folders that
//! the numbers say, and the older folders beside them stay as they were, byte for byte.
//!
//! test-pattern: handshake (C): each answer comes from the hub, `services/list` says when a process runs
//! (`skuld::wait_until`, whose deadline only bounds a failure).
#![cfg(feature = "test-hooks")]

use crate::search_deny::{Asks, project, ready};
use crate::support::{BIN, FAILED_AFTER, Root, ask};
use runstav::stores::{Kind, Numbers, Stores, TEST_NUMBERS};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn stores(root: &Root, numbers: Numbers) -> Stores {
    let at = root.dir.path();
    Stores::at(at.join("d"), at.join("s/drgnx/hub"), numbers)
}

/// The files of the store KIND of STORES by their path in its folder: the database with what is beside it, and for the
/// streams the whole folder without the journals and the worktrees.
fn files(b: &saman::Blocking, stores: &Stores, kind: Kind) -> BTreeMap<PathBuf, Vec<u8>> {
    let folder = stores.folder(kind);
    let database = format!("{}.db", kind.name());
    let mut out = BTreeMap::new();
    let mut dirs = vec![folder.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in eitri::fs::read_dir(b, &dir).unwrap().flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let name = name.to_string_lossy();
            let of_store = match kind {
                Kind::Streams => name != "journals" && name != "worktrees",
                _ => name.starts_with(&database),
            };
            if !of_store {
                continue;
            }
            if eitri::fs::is_dir(b, &path) {
                dirs.push(path);
            } else {
                let bytes = eitri::fs::read(b, &path).unwrap();
                out.insert(path.strip_prefix(&folder).unwrap().to_owned(), bytes);
            }
        }
    }
    out
}

/// The process of the service NAME runs.
fn runs(asks: &mut Asks, name: &str) {
    skuld::wait_until("the service runs", FAILED_AFTER.as_secs(), || {
        let listed = asks.call("services/list", json!({}));
        let all = listed["result"]["services"].as_array()?;
        all.iter()
            .any(|s| s["service"] == name && s["state"] == "running")
            .then_some(())
    });
}

/// What the command ARGS says on its standard output.
fn command(b: &saman::Blocking, root: &Root, args: &[&str]) -> String {
    let out = holl::proc::Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(root.vars())
        .output(b)
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The database of each store under DIR, the copies of a backup left out.
fn databases(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let (mut dirs, mut out) = (vec![dir.to_path_buf()], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in eitri::fs::read_dir(b, dir).unwrap().flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let name = name.to_string_lossy();
            if eitri::fs::is_dir(b, &path) {
                if !name.contains("backup") {
                    dirs.push(path);
                }
            } else if Kind::ALL.iter().any(|k| name == format!("{}.db", k.name())) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The text of the marks: only the stores that have a number hold it.
const MARK: &str = "quollmark";

/// The answer of the hub to METHOD with PARAMS, which is no error.
fn result(b: &saman::Blocking, root: &Root, method: &str, params: Value) -> Value {
    let mut answer = ask(b, &root.socket(b), method, params).expect("answered");
    assert!(answer["error"].is_null(), "{method}: {answer}");
    answer["result"].take()
}

/// The user's own values in `work`, `jobs`, `decisions` and `streams` of the hub, whose stores are NEW: a task, an allowed
/// address of the project at PROJ, a budget and a setting of STREAM. The id of the built-in model.
fn mark(b: &saman::Blocking, root: &Root, new: &Stores, proj: &Path, stream: &Value) -> String {
    let call = |method: &str, params: Value| result(b, root, method, params);
    call(
        "tasks/write",
        json!({"op": "create", "title": MARK, "cwd": proj}),
    );
    call("jobs/project-add", json!({"path": proj, "name": MARK}));
    call(
        "jobs/allow",
        json!({"project": MARK, "class": "net", "value": "crates.io:443"}),
    );
    let limits = json!([{"amount": 7.0, "unit": "usd"}]);
    call("budget/set", json!({"scope": scope(), "limits": limits}));
    // the budgets are saved behind the answer
    skuld::wait_until("the budget is saved", FAILED_AFTER.as_secs(), || {
        let kept: i64 = urdr::open_readonly(&new.file(Kind::Decisions))
            .ok()?
            .query_row(
                "select count(*) from decision where kind = 'budget' and instr(body, ?1)",
                [MARK],
                |r| r.get(0),
            )
            .ok()?;
        (kept == 1).then_some(())
    });
    call(
        "streams/settings-set",
        json!({"stream": stream, "key": "merge.coarse-above", "value": 4096, "req": MARK}),
    );
    let embedders = call("search/embedders", json!({}));
    embedders["builtin"]["model"].as_str().unwrap().to_owned()
}

/// The scope of the budget that [`mark`] sets.
fn scope() -> Value {
    json!({"plan": format!("plan:/{MARK}.md")})
}

/// Each mark is in what the hub reads after a restart.
fn marks_are_read(b: &saman::Blocking, root: &Root, stream: &Value) {
    let call = |method: &str, params: Value| result(b, root, method, params);
    let tasks = call("tasks/find", json!({"query": MARK}));
    assert_eq!(tasks["tasks"][0]["title"], MARK, "work: {tasks}");
    let allowed = call("jobs/allow", json!({"project": MARK, "class": "net"}));
    assert_eq!(allowed["values"], json!(["crates.io:443"]), "jobs");
    let budget = call("budget/get", json!({"scope": scope()}));
    assert_eq!(budget["limits"][0]["amount"], 7.0, "decisions: {budget}");
    let settings = call("streams/settings", json!({"stream": stream}));
    let set = json!([{"key": "merge.coarse-above", "value": 4096}]);
    assert_eq!(settings["values"], set, "streams");
    let embedders = call("search/embedders", json!({}));
    let error = embedders["builtin"]["error"].as_str().unwrap_or_default();
    assert!(error.contains(MARK), "runtime and search: {embedders}");
}

/// The streams of a state file whose store is not there: the hub runs without them, makes none, and `status` says it with
/// the path.
#[test]
fn status_names_the_streams_that_are_missing() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let (hub, _) = ready(b, &root);
        hub.end(b);
        let numbers = Numbers::WITHOUT_STATE_FILE.with(Kind::Streams, 2);
        let missing = stores(&root, numbers.clone()).file(Kind::Streams);
        root.extra
            .push((TEST_NUMBERS.to_string(), numbers.to_string()));
        let (hub, _) = ready(b, &root);
        let row = skuld::wait_until("the streams were looked at", FAILED_AFTER.as_secs(), || {
            let status = result(b, &root, "status", json!({}));
            let rows = status["store"]["stores"].as_array()?;
            rows.iter()
                .find(|r| r["file"] == "streams/streams.db")
                .cloned()
        });
        assert_eq!(row["outcome"], "refused", "{row}");
        let why = row["why"].as_str().unwrap();
        assert!(why.contains(&*missing.to_string_lossy()), "{row}");
        let doctor = command(b, &root, &["doctor"]);
        assert!(doctor.contains(&*missing.to_string_lossy()), "{doctor}");
        hub.end(b);
        assert!(!eitri::fs::present(b, missing.parent().unwrap()));
    })
    .unwrap();
}

/// Pattern C. Catches: a process or a command that does not know the numbers. It would open the older store, and the way
/// back to it would be lost.
#[test]
fn a_hub_with_numbers_leaves_the_older_folders_as_they_were() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        // the older stores: a hub with no state file makes each one, and ends
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        runs(&mut asks, "index");
        runs(&mut asks, "runners");
        let socket = root.socket(b);
        let open = json!({"root": proj, "branch": "main"});
        let opened = ask(b, &socket, "streams/open", open.clone()).expect("answered");
        assert!(opened["error"].is_null(), "{opened}");
        hub.end(b);
        let old = stores(&root, Numbers::WITHOUT_STATE_FILE);
        let before = Kind::ALL.map(|kind| files(b, &old, kind));

        // each store in a folder of its own number, as an update makes them
        let mut numbers = Numbers::WITHOUT_STATE_FILE;
        for (number, kind) in (2..).zip(Kind::ALL) {
            numbers = numbers.with(kind, number);
        }
        let new = stores(&root, numbers.clone());
        for (kind, files) in Kind::ALL.into_iter().zip(&before) {
            assert!(!files.is_empty(), "{kind:?}");
            for name in files.keys() {
                let to = new.folder(kind).join(name);
                eitri::fs::create_dir_all(b, to.parent().unwrap()).unwrap();
                eitri::fs::copy(b, old.folder(kind).join(name), &to).unwrap();
            }
        }

        root.extra
            .push((TEST_NUMBERS.to_string(), numbers.to_string()));
        // a mark in each store that has a number, and none in the older ones: what reads an older store does not find it
        let stream = opened["result"]["trunk"].clone();
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        runs(&mut asks, "index");
        runs(&mut asks, "runners");
        let model = mark(b, &root, &new, &proj, &stream);
        hub.end(b);
        // the model's install row: the hub takes it out of runtime.db and puts it into search.db, which the search reads
        let failed = json!({"state": "failed", "reason": {"kind": "import", "detail": MARK}});
        let row =
            format!("insert into kv(key, value) values ('search.install.{model}', '{failed}');");
        urdr::seed_into(b, &new.file(Kind::Runtime), &row).unwrap();

        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        runs(&mut asks, "index");
        runs(&mut asks, "runners");
        marks_are_read(b, &root, &stream);
        // the search
        asks.indexed(&proj, "quokka_dig");
        // the streams
        let opened = ask(b, &socket, "streams/open", open).expect("answered");
        assert!(opened["error"].is_null(), "{opened}");
        // a job, to its end
        let start = json!({"argv": ["true"], "cwd": proj, "name": "one"});
        let started = ask(b, &socket, "exec/start", start).expect("answered");
        let id = started["result"]["id"].as_str().expect("an id").to_owned();
        skuld::wait_until("the job ends", FAILED_AFTER.as_secs(), || {
            let row = ask(b, &socket, "exec/get", json!({"id": id}))?;
            (row["result"]["status"] == "done").then_some(())
        });
        // the commands, beside the hub
        let plan: Value =
            serde_json::from_str(&command(b, &root, &["store", "plan", "--json"])).unwrap();
        let mut planned: Vec<PathBuf> = plan["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["class"] != "derived")
            .map(|row| PathBuf::from(row["path"].as_str().unwrap()))
            .collect();
        planned.sort();
        let mut want: Vec<PathBuf> = Kind::ALL.map(|kind| new.file(kind)).into();
        want.sort();
        assert_eq!(planned, want, "`store plan` looks at the stores in use");
        let doctor = command(b, &root, &["doctor", "--json"]);
        assert!(!doctor.is_empty());
        assert!(!doctor.contains("were not looked at"), "{doctor}");
        hub.end(b);

        for (kind, before) in Kind::ALL.into_iter().zip(&before) {
            let after = files(b, &old, kind);
            let names =
                |files: &BTreeMap<PathBuf, Vec<u8>>| files.keys().cloned().collect::<Vec<_>>();
            assert_eq!(names(&after), names(before), "{kind:?}");
            for (name, bytes) in before {
                assert!(
                    after[name] == *bytes,
                    "{kind:?}: {} changed",
                    name.display()
                );
            }
        }
        // the doctor, with no hub to ask, looks at the log of the `work.db` in use
        for (stores, size) in [(&old, 4096), (&new, 8192)] {
            let mut log = stores.file(Kind::Work).into_os_string();
            log.push("-wal");
            eitri::fs::write(b, &log, vec![0u8; size]).unwrap();
        }
        let doctor: Value =
            serde_json::from_str(&command(b, &root, &["doctor", "--json"])).unwrap();
        assert_eq!(doctor["store"]["wal_bytes"], 8192, "{doctor}");
        let jobs = urdr::open_readonly(&new.file(Kind::Jobs)).unwrap();
        let kept: i64 = jobs
            .query_row("select count(*) from job where id = ?1", [&id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, 1, "the job is in the store in use");
        // and no store is at a third place
        let mut known: Vec<PathBuf> = Kind::ALL.map(|kind| old.file(kind)).into();
        known.extend(want);
        known.sort();
        assert_eq!(databases(b, root.dir.path()), known);
    })
    .unwrap();
}

/// A process of the hub that gets no numbers, or no whole list of them, does not start: it names what it did not get, before
/// it looks for its link.
#[test]
fn a_process_of_the_hub_without_the_numbers_does_not_start() {
    saman::entry(|b| {
        let root = Root::new(b);
        let said = |name: &str, numbers: Option<&str>| {
            let dir = root.dir.path().join("s/drgnx/hub/service").join(name);
            let socket = root.dir.path().join("r").join(name);
            let out = holl::proc::Command::new(BIN)
                .args(["service", name])
                .arg(dir)
                .arg(socket)
                .args(numbers)
                .env_clear()
                .envs(root.vars())
                .output(b)
                .unwrap();
            assert!(!out.status.success(), "{name} {numbers:?}");
            String::from_utf8_lossy(&out.stderr).into_owned()
        };
        let link = "no link to a hub";
        for name in ["index", "runners"] {
            for wrong in [None, Some(""), Some("work=1,jobs=1")] {
                let why = said(name, wrong);
                assert!(!why.contains(link), "{name} {wrong:?}: {why}");
            }
            let why = said(name, Some("without-state-file"));
            assert!(why.contains(link), "{name}: {why}");
        }
        assert_eq!(databases(b, root.dir.path()), Vec::<PathBuf>::new());
    })
    .unwrap();
}
