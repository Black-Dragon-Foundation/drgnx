//! The coordination tools (Tasks 7 and 8): who an agent is, the guard, the report limit, the report tools' rules, and
//! the old Lisp tools' cases replayed.  `test/fixtures/coord-parity/tools-*.input.json` is run against the Rust
//! tools with the case's clock and identities; each answer and the tables must equal `CASE.expect.json`, which the
//! old Lisp tools produced and which is now frozen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use urdr::graph::entity::Home;

use mimir::{BoxFuture, ToolResult};
use norn::identity::Identity;
use norn::store::CoordDb;
use serde_json::{Value, json};
use urdr::Connection;
use verk::guard::IDENTITY_ARGS;
use verk::{Clock, Coord, Hub, SessionRow, tools};

use crate::fixtures;

/// A hub that answers no `agents/list` (as when none runs) and counts what it is told.
#[derive(Default)]
struct CountingHub {
    notified: AtomicUsize,
}

impl Hub for CountingHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {
        self.notified.fetch_add(1, Ordering::SeqCst);
    }
}

/// A `work.db` in a temporary directory, the tools' `Coord` on it, and its clock.
struct World {
    dir: tempfile::TempDir,
    file: PathBuf,
    db: CoordDb,
    hub: Arc<CountingHub>,
    time: Arc<AtomicU64>,
    coord: Arc<Coord>,
    /// The agent `work_status` is called as: the one whose project holds the world's plans.
    reader: Option<Identity>,
}

impl World {
    fn new(b: &saman::Blocking, setup: &[&str]) -> World {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        crate::seeded_work_db(b, &file, setup);
        let db = CoordDb::spawn(b, &file);
        let hub = Arc::new(CountingHub::default());
        let time = Arc::new(AtomicU64::new(1_000.5f64.to_bits()));
        let coord = Arc::new(World::coord_on(&db, &hub, &time));
        World {
            dir,
            file,
            db,
            hub,
            time,
            coord,
            reader: None,
        }
    }

    fn coord_on(db: &CoordDb, hub: &Arc<CountingHub>, time: &Arc<AtomicU64>) -> Coord {
        let t = time.clone();
        let clock: Clock = Arc::new(move || f64::from_bits(t.load(Ordering::SeqCst)));
        Coord::with_clock(db.clone(), hub.clone(), clock)
    }

    /// A `Coord` as after a hub restart: the same store, nothing in memory.
    fn restarted(&self) -> Arc<Coord> {
        Arc::new(World::coord_on(&self.db, &self.hub, &self.time))
    }

    fn at(&self, t: f64) {
        self.time.store(t.to_bits(), Ordering::SeqCst);
    }

    async fn call(&self, who: &Identity, name: &str, args: Value) -> (bool, String) {
        call_on(&self.coord, who, name, args).await
    }

    fn conn(&self) -> Connection {
        urdr::open_fixture(&self.file).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn text(&self, sql: &str) -> Option<String> {
        self.conn().query_row(sql, [], |r| r.get(0)).ok()
    }

    /// Rows any tool could have written (the setup's own rows and the three schema keys apart).
    fn written(&self) -> i64 {
        self.count(
            "select (select count(*) from event) + (select count(*) from message) + (select count(*) from card)
                  + (select count(*) from decision)
                  + (select count(*) from agent where seen > 1.0)
                  + (select count(*) from meta where key not in ('schema', 'compat-read', 'instance'))",
        )
    }
}

/// Call tool NAME as the server does: its check, then its call.  (error?, text).
async fn call_on(coord: &Arc<Coord>, who: &Identity, name: &str, args: Value) -> (bool, String) {
    let all = tools();
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    if let Err(e) = tool.check(&args) {
        return (true, e.to_string());
    }
    let ctx = (coord.clone(), who.clone());
    match tool.call(&ctx, args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => (false, text),
        ToolResult::Err(fail) => (true, fail.to_string()),
    }
}

fn session(agent: &str, job: Option<&str>, home: &Path) -> Identity {
    Identity::Session {
        agent: agent.into(),
        sid: "s1".into(),
        profile: None,
        job: job.map(str::to_owned),
        task: None,
        home: home.to_path_buf(),
    }
}

/// One valid call of each of this task's tools.
fn report_calls() -> Vec<(&'static str, Value)> {
    vec![
        ("hello", json!({})),
        ("report_edit", json!({"paths": ["a.rs"]})),
        ("report_test", json!({"command": "make"})),
        ("ask_user", json!({"question": "Which?"})),
        ("list_agents", json!({})),
    ]
}

#[test]
fn identity_args_are_refused() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let who = session("s-1", None, w.dir.path());
            let all = tools();
            assert!(!all.is_empty());
            for tool in &all {
                for k in IDENTITY_ARGS {
                    let mut args = serde_json::Map::new();
                    args.insert(k.into(), json!("s-2"));
                    let (error, text) = w.call(&who, tool.name(), Value::Object(args)).await;
                    assert!(error, "{} took `{k}`: {text}", tool.name());
                    assert!(
                        text.starts_with(&format!("{k}: ")),
                        "{}: {text}",
                        tool.name()
                    );
                }
            }
            assert_eq!(w.written(), 0, "nothing is written");
        })
    })
    .unwrap()
}

#[test]
fn user_is_never_an_identity() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            for id in ["user", "User", " USER ", "uSeR"] {
                let who = session(id, None, w.dir.path());
                for (name, args) in report_calls() {
                    let (error, text) = w.call(&who, name, args).await;
                    assert!(
                        error && text.starts_with("\"user\" is the user"),
                        "{id} {name}: {text}"
                    );
                }
            }
            assert_eq!(w.written(), 0);
        })
    })
    .unwrap()
}

#[test]
fn none_identity_reads_but_never_writes() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            for (name, args) in report_calls() {
                let (error, text) = w.call(&Identity::None, name, args).await;
                if name == "list_agents" {
                    assert_eq!((error, text.as_str()), (false, "null"));
                } else {
                    assert!(
                        error && text.contains("no agent identity"),
                        "{name}: {text}"
                    );
                    // the hub takes identity from the session socket, never from an environment variable
                    assert!(!text.contains("DRGNX_AGENT"), "{name}: {text}");
                }
            }
            assert_eq!(w.written(), 0);
        })
    })
    .unwrap()
}

#[test]
fn outside_is_refused_the_job_tools() {
    saman::entry(|b| saman::block_on_current(async {
        let w = World::new(b, &[
            "insert into job (id, title, plan, repo, status, created, data) values ('j1', 'Job', null, null, 'running', 1.0, null)",
            "insert into jtask (id, job, n, title, role, status) values ('j1#1', 'j1', 1, 'One', 'implement', 'ready')",
        ]);
        let out = Identity::outside(
            "claude",
            4242,
            Some(1_700_000_000.0),
            Some(w.dir.path().into()),
        )
        .unwrap();
        let refused = "task j1#1 is a drgnx job's task: an outside agent names no job task";
        for name in ["hello", "ask_user"] {
            let args = if name == "hello" {
                json!({"task": "j1#1"})
            } else {
                json!({"question": "ok?", "task": "j1#1"})
            };
            assert_eq!(
                w.call(&out, name, args).await,
                (true, refused.to_string()),
                "{name}"
            );
        }
        // the job tools (Task 8), each as the Lisp refuses it; skipped until they are in the list
        let job_tools = [
            (
                "record_decision",
                json!({"kind": "build", "subject": "s", "reason": "r", "seen_version": 0}),
                "record_decision needs the user's binding for claude agents in this folder",
            ),
            (
                "claim_task",
                json!({"task": "j1#1", "seen_version": 0}),
                "claim_task needs the user's binding for claude agents in this folder",
            ),
            (
                "update_task",
                json!({"task": "j1#1", "status": "running", "seen_version": 0}),
                "update_task needs the user's binding for claude agents in this folder",
            ),
            (
                "complete_task",
                json!({"task": "j1#1", "seen_version": 0}),
                "complete_task needs the user's binding for claude agents in this folder",
            ),
            (
                "escalate",
                json!({"subject": "s", "text": "t", "seen_version": 0}),
                "ask the user with work op=ask",
            ),
        ];
        let names: Vec<String> = tools().iter().map(|t| t.name().to_owned()).collect();
        for (name, args, says) in job_tools {
            if names.iter().any(|n| n == name) {
                let (error, text) = w.call(&out, name, args).await;
                assert!(error && text.contains(says), "{name}: {text}");
            }
        }
        assert_eq!(w.written(), 0);
        assert_eq!(
            w.text("select status || ':' || coalesce(agent, '') from jtask where id = 'j1#1'"),
            Some("ready:".into())
        );
        // what an outside agent may write carries no job and no task
        let (error, text) = w
            .call(&out, "report_test", json!({"command": "make"}))
            .await;
        assert!(!error, "{text}");
        assert!(out.id().unwrap().starts_with("ext:claude:4242-"));
        assert_eq!(
            w.count(&format!(
                "select count(*) from event where agent = '{}' and job is null and task is null",
                out.id().unwrap()
            )),
            1
        );
    })).unwrap()
}

#[test]
fn report_rate_window_and_card_hour_end_exactly_on_the_boundary() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let who = session("s-1", Some("j1"), w.dir.path());
            let report = || w.call(&who, "report_test", json!({"command": "make check"}));
            let cards = || w.count("select count(*) from card where kind = 'rate' and job = 'j1'");
            let t0 = 1_700_000_000.5;
            w.at(t0);
            for _ in 0..20 {
                assert!(!held(&report().await.1));
            }
            assert!(held(&report().await.1));
            assert_eq!(cards(), 1);
            // reports exactly a minute old no longer count
            w.at(t0 + 60.0);
            for i in 0..20 {
                assert!(!held(&report().await.1), "report {i} a minute on");
            }
            assert!(held(&report().await.1));
            assert_eq!(cards(), 1);
            // exactly an hour after the card, the user is told again
            w.at(t0 + 3600.0);
            for _ in 0..20 {
                assert!(!held(&report().await.1));
            }
            assert!(held(&report().await.1));
            assert_eq!(cards(), 2, "an hour is not within the hour");
        })
    })
    .unwrap()
}

fn held(text: &str) -> bool {
    text.starts_with("HELD: more than 20 reports a minute (20 a minute is the limit)")
}

#[test]
fn report_rate_holds_the_21st_and_tells_once_an_hour() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let who = session("s-1", Some("j1"), w.dir.path());
            let report = || w.call(&who, "report_test", json!({"command": "make check"}));
            let cards = || w.count("select count(*) from card where kind = 'rate' and job = 'j1'");
            let t0 = 1_700_000_000.5;
            w.at(t0);
            for i in 0..20 {
                let (error, text) = report().await;
                assert!(!error && !held(&text), "report {i}: {text}");
            }
            let (error, text) = report().await;
            assert!(!error && held(&text), "the 21st is held: {text}");
            assert_eq!(
                w.count("select count(*) from event where kind = 'test'"),
                20,
                "a held report writes nothing"
            );
            assert_eq!(cards(), 1, "the user is told");
            assert_eq!(
                w.text("select value from meta where key = 'rate-told:s-1'"),
                Some(t0.to_string())
            );
            assert!(held(&report().await.1));
            assert_eq!(cards(), 1, "told once");
            // a minute on, the agent reports again; held again within the hour, nobody is told twice
            w.at(t0 + 61.0);
            for _ in 0..20 {
                assert!(!held(&report().await.1));
            }
            assert!(held(&report().await.1));
            assert_eq!(cards(), 1);
            // an hour on, the user is told again
            w.at(t0 + 3700.0);
            for _ in 0..20 {
                assert!(!held(&report().await.1));
            }
            assert!(held(&report().await.1));
            assert_eq!(cards(), 2);
            // a hub started again counts afresh, and the store's stamp keeps the card to one an hour
            let again = w.restarted();
            w.at(t0 + 3710.0);
            for _ in 0..20 {
                assert!(!held(
                    &call_on(&again, &who, "report_test", json!({"command": "x"}))
                        .await
                        .1
                ));
            }
            assert!(held(
                &call_on(&again, &who, "report_test", json!({"command": "x"}))
                    .await
                    .1
            ));
            assert_eq!(cards(), 2, "the store remembers it told");
            assert!(
                w.hub.notified.load(Ordering::SeqCst) >= 80,
                "every report tells the hub"
            );
        })
    })
    .unwrap()
}

/// Pattern D. `report_edit` with `claim: true` (the org folder's shell hook, for a view file a command changed)
/// records the claim in the edit event, which the view watcher reads.
#[test]
fn report_edit_records_a_claim() {
    saman::entry(|b| saman::block_on_current(async {
        let w = World::new(b, &[]);
        let proj = eitri::fs::canonicalize_async(w.dir.path()).await.unwrap().join("org");
        eitri::fs::create_dir_async(&proj).await.unwrap();
        let who = session("s-1", None, &proj);
        let (error, text) = w
            .call(
                &who,
                "report_edit",
                json!({"paths": ["docs/plans/drgnx/p.md"], "claim": true, "summary": "sed -i"}),
            )
            .await;
        assert!(!error, "{text}");
        let data: Value =
            serde_json::from_str(&w.text("select data from event where id = 1").unwrap()).unwrap();
        assert_eq!(
            data,
            json!({"root": proj.to_str().unwrap(), "paths": ["docs/plans/drgnx/p.md"], "claim": true})
        );
    })).unwrap()
}

#[test]
fn report_edit_path_rules() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let proj = eitri::fs::canonicalize_async(w.dir.path())
                .await
                .unwrap()
                .join("proj");
            eitri::fs::create_dir_async(&proj).await.unwrap();
            let who = session("s-1", None, &proj);
            let (error, text) = w
                .call(
                    &who,
                    "report_edit",
                    json!({"paths": ["src/a.rs", "./b.rs"]}),
                )
                .await;
            assert!(!error, "{text}");
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["paths"], 2);
            let data: Value =
                serde_json::from_str(&w.text("select data from event where id = 1").unwrap())
                    .unwrap();
            assert_eq!(
                data,
                json!({"root": proj.to_str().unwrap(), "paths": ["src/a.rs", "b.rs"]})
            );
            for (paths, n) in [
                (json!("x.rs, y.rs"), 2),
                (json!("one.rs\n two, three.rs\n"), 2),
            ] {
                let (error, text) = w.call(&who, "report_edit", json!({"paths": paths})).await;
                assert!(!error, "{text}");
                assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["paths"], n);
            }
            let refusals = [
                (
                    "../x",
                    "../x has a `..': name it from the folder you work in".to_string(),
                ),
                (
                    "a/../../x",
                    "a/../../x has a `..': name it from the folder you work in".to_string(),
                ),
                ("/ssh:x:/y", "/ssh:x:/y is not a local path".to_string()),
                (
                    "/sudo::/etc/x",
                    "/sudo::/etc/x is not a local path".to_string(),
                ),
                (
                    "/etc/passwd",
                    format!(
                        "/etc/passwd is outside {}, the folder you work in",
                        proj.display()
                    ),
                ),
            ];
            for (path, says) in refusals {
                let (error, text) = w.call(&who, "report_edit", json!({"paths": [path]})).await;
                assert_eq!((error, text), (true, says), "{path}");
            }
            let many: Vec<String> = (0..1001).map(|i| format!("f{i}.rs")).collect();
            let (error, text) = w.call(&who, "report_edit", json!({"paths": many})).await;
            assert_eq!(
                (error, text.as_str()),
                (true, "1001 paths: at most 1000 in one report")
            );
            // a root of `/` is too wide: an agent started in the wrong place
            let wide = session("s-2", None, Path::new("/"));
            let (error, text) = w
                .call(&wide, "report_edit", json!({"paths": ["etc/x"]}))
                .await;
            assert!(
                error && text.starts_with("The folder you work in is / — "),
                "{text}"
            );
            assert_eq!(
                w.count("select count(*) from event"),
                3,
                "only the reports that passed"
            );
        })
    })
    .unwrap()
}

#[test]
fn hello_cwd_must_be_inside_home() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let proj = eitri::fs::canonicalize_async(w.dir.path())
                .await
                .unwrap()
                .join("proj");
            eitri::fs::create_dir_all_async(proj.join("sub"))
                .await
                .unwrap();
            let who = session("s-1", None, &proj);
            let (error, text) = w.call(&who, "hello", json!({"cwd": "/"})).await;
            assert_eq!(
                (error, text),
                (
                    true,
                    format!(
                        "/ is outside {}, the folder this server was started in",
                        proj.display()
                    )
                )
            );
            let (error, text) = w.call(&who, "hello", json!({"cwd": "missing"})).await;
            assert_eq!(
                (error, text),
                (true, format!("{}/missing is not a folder", proj.display()))
            );
            assert_eq!(w.written(), 0);
            let (error, text) = w
                .call(
                    &who,
                    "hello",
                    json!({"cwd": "sub", "name": "claude · test", "plan": "p\nq"}),
                )
                .await;
            assert!(!error, "{text}");
            let sub = proj.join("sub").to_str().unwrap().to_owned();
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap(),
                json!({"agent": "s-1", "version": 0, "cwd": sub, "worktree": null, "base": null})
            );
            assert_eq!(
                w.text("select name || '|' || cwd || '|' || plan from agent where id = 's-1'"),
                Some(format!("claude · test|{sub}|p q"))
            );
            assert_eq!(
                w.text("select summary from event where kind = 'start'"),
                Some(format!("claude · test started in {sub}"))
            );
            // a later hello without a cwd keeps the registered one
            let (_, text) = w.call(&who, "hello", json!({})).await;
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap()["cwd"],
                json!(sub)
            );
            // an outside bridge that named no folder has none to register
            let lost = Identity::outside("zed", 7, Some(1.0), None).unwrap();
            let (error, text) = w.call(&lost, "hello", json!({})).await;
            assert!(
                error && text.starts_with("No folder is known for you"),
                "{text}"
            );
        })
    })
    .unwrap()
}

fn script(b: &saman::Blocking, path: &Path, body: &str) {
    hlaup::write(b, path, format!("#!/bin/sh\n{body}\n")).unwrap();
}

/// git for the fixture itself: no overrides, `HOME` in the temporary root.
fn plain_git(b: &saman::Blocking, home: &Path, cwd: &Path, args: &[&str]) -> String {
    let env = vec![
        (stig::HOME_VAR.into(), home.as_os_str().to_owned()),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
    ];
    let out = crate::run_child(b, "/usr/bin/git", args, cwd, env);
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn hello_git_read_runs_no_hook_or_fsmonitor() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let root = eitri::fs::canonicalize_async(w.dir.path()).await.unwrap();
            let repo = root.join("repo");
            plain_git(
                b,
                &root,
                &root,
                &["-c", "init.defaultBranch=main", "init", "-q", "repo"],
            );
            crate::put_file(b, repo.join("a"), "a\n");
            plain_git(b, &root, &repo, &["add", "a"]);
            plain_git(
                b,
                &root,
                &repo,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "one",
                ],
            );
            let canary = root.join("canary");
            let c = canary.display();
            for hook in [
                "post-checkout",
                "post-index-change",
                "reference-transaction",
                "pre-auto-gc",
            ] {
                script(
                    b,
                    &repo.join(".git/hooks").join(hook),
                    &format!("echo {hook} >> '{c}'"),
                );
            }
            let fsmon = root.join("fsmonitor");
            script(b, &fsmon, &format!("echo fsmonitor >> '{c}'; exit 1"));
            plain_git(
                b,
                &root,
                &repo,
                &["config", "core.fsmonitor", fsmon.to_str().unwrap()],
            );
            let head = plain_git(b, &root, &repo, &["rev-parse", "HEAD"]);

            let who = session("s-1", None, &repo);
            let (error, text) = w.call(&who, "hello", json!({})).await;
            assert!(!error, "{text}");
            let answer: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(answer["worktree"], json!(repo.to_str().unwrap()));
            assert_eq!(answer["base"], json!(head));
            assert_eq!(
                w.text("select branch from agent where id = 's-1'"),
                Some("main".into())
            );
            assert!(
                !eitri::fs::present_async(&canary).await,
                "a hook or the fsmonitor ran: {:?}",
                eitri::read_string_async(&canary, 1 << 20).await
            );
            // the control: plain git runs the planted fsmonitor
            plain_git(b, &root, &repo, &["status", "--porcelain"]);
            assert!(
                eitri::fs::present_async(&canary).await,
                "the fixture's fsmonitor never ran, so the test proves nothing"
            );
        })
    })
    .unwrap()
}

// ---- the Lisp oracle's cases ----

/// "__REP:C:N__" is the character C, N times.
fn expand(v: Value) -> Value {
    match v {
        Value::String(s) => {
            let rep = s
                .strip_prefix("__REP:")
                .and_then(|r| r.strip_suffix("__"))
                .and_then(|r| r.split_once(':'));
            match rep {
                Some((c, n)) if c.chars().count() == 1 => {
                    Value::String(c.repeat(n.parse().expect("repeat count")))
                }
                _ => Value::String(s),
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(expand).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, expand(v))).collect()),
        v => v,
    }
}

/// Every number as a float, so `100` and `100.0` compare equal.
fn norm(v: Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.into_iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, norm(v))).collect()),
        v => v,
    }
}

/// One table as the oracle dumps it (on schema 7 through the compat views and the kept tables): rows in rowid order
/// (`meta` by key, `decision` by number, the other views by their first columns), `data` parsed.  The kept tables'
/// new `tx` and `entity` columns are left out, and so are the keys the schema bump and the migration add to `meta`.
fn dump(conn: &Connection, table: &str) -> Value {
    let cols: Vec<String> = {
        let mut st = conn
            .prepare("select name from pragma_table_info(?1)")
            .unwrap();
        st.query_map([table], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|c: &String| !["tx", "entity"].contains(&c.as_str()))
            .collect()
    };
    let pairs: Vec<String> = cols.iter().map(|c| format!("'{c}', \"{c}\"")).collect();
    let order = match table {
        "meta" => "key",
        "decision" => "n",
        "jtask" | "jdep" | "node" | "edge" => "1, 2",
        _ => "rowid",
    };
    let sql = format!(
        "select coalesce(json_group_array(json_object({})), '[]') from (select * from {table} order by {order})",
        pairs.join(", ")
    );
    let text: String = conn.query_row(&sql, [], |r| r.get(0)).unwrap();
    let mut rows: Value = serde_json::from_str(&text).unwrap();
    for row in rows.as_array_mut().unwrap() {
        if let Some(Value::String(d)) = row.get("data").cloned() {
            row["data"] = serde_json::from_str(&d).unwrap();
        }
    }
    rows
}

/// A scan's nodes and edges as the oracle's setup inserts them (`insert into node ...`, `insert into edge ...`).  The
/// migration would not carry them (the toy sources `f1` are an unknown form, the paths are relative, and an edge may
/// end at a node that is not there), and the scan's own door is Task 15a/16: the replay makes them as entities, as an
/// old scan stored them (`graph/put-parsed` now refuses a plan or task: those are `records import`'s).
struct Scanned {
    nodes: Vec<[Option<String>; 10]>,
    edges: Vec<[Option<String>; 5]>,
}

impl Scanned {
    /// The rows the statements insert, read back from a scratch schema-6 database.
    fn of(statements: &[&str]) -> Scanned {
        let c = urdr::open_memory().unwrap();
        // schema 6's two tables, only to hold the statements' rows
        c.execute_batch(
            "create table node (id text primary key, kind text, title text, path text, line integer, status text,
               parent text, ord integer, source text, data text check (data is null or json_valid(data)), updated real);
             create table edge (src text, dst text, kind text, origin text, source text, primary key (src, dst, kind));",
        )
        .unwrap();
        for sql in statements {
            c.execute_batch(sql).unwrap();
        }
        let nodes = {
            let mut st = c
                .prepare(
                    "select id, kind, title, path, cast(line as text), status, parent, cast(ord as text), source, data \
                     from node order by rowid",
                )
                .unwrap();
            st.query_map([], |r| {
                let mut row: [Option<String>; 10] = Default::default();
                for (i, v) in row.iter_mut().enumerate() {
                    *v = r.get(i)?;
                }
                Ok(row)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        let edges = {
            let mut st = c
                .prepare("select src, dst, kind, origin, source from edge order by rowid")
                .unwrap();
            st.query_map([], |r| {
                let mut row: [Option<String>; 5] = Default::default();
                for (i, v) in row.iter_mut().enumerate() {
                    *v = r.get(i)?;
                }
                Ok(row)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        Scanned { nodes, edges }
    }
}

impl World {
    /// Put SCANNED into the store as parsed entities.  A scan's task ids are absolute paths (`task:/…`, call 6: the
    /// `node` view lists no other), so the toy `task:a#1` becomes `task:/a#1`, and as a parent too; an edge to a node
    /// that is not there gets a stub entity (schema 7 has no dangling ends); a link the kinds do not allow is a
    /// `relates` with `data.was`, as the migration makes it.
    async fn put_scanned(&self, scanned: Scanned) {
        use norn::kinds::link_allowed;
        use urdr::graph::entity::{self, EntityNew, Origin};
        use urdr::graph::{Class, TxMeta, link};
        let abs = |id: &str| match id.strip_prefix("task:") {
            Some(rest) if !rest.starts_with('/') => format!("task:/{rest}"),
            _ => id.to_owned(),
        };
        self.db
            .write(TxMeta::new("scan", Class::System, "scan"), move |tx| {
                let mut ids: std::collections::HashMap<String, (i64, String)> = Default::default();
                for [
                    id,
                    kind,
                    title,
                    path,
                    line,
                    status,
                    parent,
                    ord,
                    source,
                    data,
                ] in scanned.nodes
                {
                    let (id, kind) = (abs(&id.unwrap()), kind.unwrap());
                    let mut d = data
                        .and_then(|d| serde_json::from_str::<Value>(&d).ok())
                        .and_then(|d| d.as_object().cloned())
                        .unwrap_or_default();
                    if let Some(p) = path {
                        d.insert("path".into(), json!(p));
                    }
                    if let Some(l) = line {
                        d.insert("line".into(), json!(l.parse::<i64>().unwrap()));
                    }
                    if let Some(p) = parent {
                        d.insert("parent".into(), json!(abs(&p)));
                    }
                    if let Some(o) = ord {
                        d.insert("ord".into(), json!(o.parse::<i64>().unwrap()));
                    }
                    let recorded = source.as_deref() == Some("recorded");
                    let made = entity::create(
                        tx,
                        EntityNew {
                            id: id.clone(),
                            kind: kind.clone(),
                            home: Home::found(None, "a fixture"),
                            title,
                            status,
                            body: None,
                            priority: None,
                            assignee: None,
                            data: Value::Object(d),
                            origin: if recorded {
                                Origin::Recorded
                            } else {
                                Origin::Parsed
                            },
                            source,
                        },
                    )?;
                    ids.insert(id, (made.n, kind));
                }
                for [src, dst, kind, origin, source] in scanned.edges {
                    let mut end = |tx: &mut norn::store::WTx<'_>, id: String| {
                        if let Some(found) = ids.get(&id) {
                            return Ok::<_, norn::store::CoordError>(found.clone());
                        }
                        let kind = id.split(':').next().unwrap().to_owned();
                        let made = entity::create(
                            tx,
                            EntityNew {
                                id: id.clone(),
                                kind: kind.clone(),
                                home: Home::found(None, "a fixture"),
                                title: None,
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({}),
                                origin: Origin::Inferred,
                                source: None,
                            },
                        )?;
                        ids.insert(id, (made.n, kind.clone()));
                        Ok((made.n, kind))
                    };
                    let (s, sk) = end(tx, abs(&src.unwrap()))?;
                    let (d, dk) = end(tx, abs(&dst.unwrap()))?;
                    let old = kind.unwrap();
                    let (kind, data) = if link_allowed(&old, &sk, &dk) {
                        (old, None)
                    } else {
                        ("relates".to_owned(), Some(json!({ "was": old })))
                    };
                    let origin = origin
                        .as_deref()
                        .and_then(Origin::parse)
                        .unwrap_or(Origin::Imported);
                    link::add(tx, s, &kind, d, data, origin, source.as_deref())?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }
}

/// What the comparison looks at: the writers' `meta` keys only (the schema-6 file, its migration and the bump keep
/// their own), the view tables in a fixed order (their rows have no rowid to be in), and no `root` of a test report
/// (the worktree that `history/marks` finds it by, which the oracle does not record).
fn tidy(table: &str, mut rows: Value) -> Value {
    let list = rows.as_array_mut().unwrap();
    match table {
        "meta" => list.retain(|r| {
            !["schema", "compat-read", "instance"].contains(&r["key"].as_str().unwrap_or(""))
        }),
        "jtask" | "jdep" => list.sort_by_key(|r| r.to_string()),
        "event" => {
            for data in list.iter_mut().filter_map(|r| r["data"].as_object_mut()) {
                data.remove("root");
            }
        }
        _ => {}
    }
    rows
}

/// The identity a case's call names: {agent, job?, task?} (a session), {outside, tag} or null.
fn identity_of(v: &Value) -> Identity {
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if v.is_null() {
        Identity::None
    } else if let Some(kind) = text("outside") {
        Identity::Outside {
            id: format!("ext:{kind}:{}", text("tag").unwrap()),
            kind,
            home: None,
            role: None,
        }
    } else {
        Identity::Session {
            agent: text("agent").unwrap(),
            sid: "s1".into(),
            profile: None,
            job: text("job"),
            task: text("task"),
            home: PathBuf::from("/nonexistent-parity"),
        }
    }
}

/// A tool's text as compared: JSON as its value (the key order is the answer structs'), any other text as itself.
fn answer(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(Value::String(t)) = v.get("text")
        && let Ok(parsed) = serde_json::from_str::<Value>(t)
    {
        v["text"] = norm(parsed);
    }
    v
}

#[test]
fn every_tool_fixture_replays() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = fixtures(b).join("coord-parity");
            let mut inputs: Vec<PathBuf> = eitri::fs::read_dir_async(&dir)
                .await
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    let name = p.file_name().unwrap().to_string_lossy();
                    name.starts_with("tools-") && name.ends_with(".input.json")
                })
                .collect();
            inputs.sort();
            assert!(!inputs.is_empty(), "no tool cases in {}", dir.display());
            for path in inputs {
                let name = path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .replace(".input.json", "");
                let input = expand(
                    serde_json::from_slice(&eitri::fs::read_async(&path).await.unwrap()).unwrap(),
                );
                let expect = expand(
                    serde_json::from_slice(
                        &eitri::fs::read_async(dir.join(format!("{name}.expect.json")))
                            .await
                            .unwrap(),
                    )
                    .unwrap(),
                );
                let setup: Vec<&str> = input["setup"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap())
                    .collect();
                // the scan's rows are not the migration's to carry (see `Scanned`): the rest of the setup is
                let (scan, setup): (Vec<&str>, Vec<&str>) = setup.into_iter().partition(|s| {
                    s.starts_with("insert into node ") || s.starts_with("insert into edge ")
                });
                let mut w = World::new(b, &setup);
                if !scan.is_empty() {
                    w.put_scanned(Scanned::of(&scan)).await;
                }
                let calls = input["calls"].as_array().unwrap();
                // `work_status` answers for the caller's project: its plans are one agent's, which asks
                if calls.iter().any(|c| c["tool"] == "work_status") {
                    read_by_one(b, &mut w).await;
                }
                let wanted = expect["results"].as_array().unwrap();
                assert_eq!(calls.len(), wanted.len(), "case {name}");
                for (i, (call, want)) in calls.iter().zip(wanted).enumerate() {
                    w.at(call["now"].as_f64().expect("a tool call names its time"));
                    let who = match &w.reader {
                        Some(reader) if call["tool"] == "work_status" => reader.clone(),
                        _ => identity_of(&call["identity"]),
                    };
                    let (error, text) = w
                        .call(&who, call["tool"].as_str().unwrap(), call["args"].clone())
                        .await;
                    let mut got = serde_json::Map::new();
                    got.insert(
                        if error { "error" } else { "text" }.into(),
                        Value::String(text),
                    );
                    let got = Value::Object(got);
                    assert_eq!(answer(&got), answer(want), "case {name}, call {i}");
                }
                let conn = w.conn();
                for (table, rows) in expect["tables"].as_object().unwrap() {
                    assert_eq!(
                        norm(tidy(table, dump(&conn, table))),
                        norm(tidy(table, rows.clone())),
                        "case {name}, table {table}"
                    );
                }
            }
        })
    })
    .unwrap()
}

// ---- Task 8's rules the oracle cannot reach ----

/// A hub that runs two sessions.
struct SessionsHub;

impl Hub for SessionsHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async {
            Some(vec![
                serde_json::from_value(json!({"id": "hub-7", "name": "claude · b"})).unwrap(),
                serde_json::from_value(json!({"id": "hub-8", "job": "other"})).unwrap(),
            ])
        })
    }
    fn notify(&self) {}
}

#[test]
fn send_message_resolves_a_hub_session_by_id_or_name() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let coord = Arc::new(Coord::new(w.db.clone(), Arc::new(SessionsHub)));
            let who = session("s-1", None, w.dir.path());
            for (to, id) in [("hub-7", 1), ("claude · b", 2), ("hub-8", 3)] {
                let (error, text) = call_on(
                    &coord,
                    &who,
                    "send_message",
                    json!({"to": to, "text": "hi", "seen_version": 0}),
                )
                .await;
                assert!(!error, "{to}: {text}");
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap()["id"],
                    id,
                    "{to}"
                );
            }
            assert_eq!(
                w.count("select count(*) from message where recipient = 'hub-7'"),
                2,
                "a name is stored as the session's id"
            );
            let (error, text) = call_on(
                &coord,
                &who,
                "send_message",
                json!({"to": "ghost", "text": "hi", "seen_version": 0}),
            )
            .await;
            assert_eq!(
                (error, text.as_str()),
                (
                    true,
                    "No agent \"ghost\" (work op=agents names them; \"user\" is the user)"
                ),
                "a hub answered, so the suffix about no hub is not there"
            );
        })
    })
    .unwrap()
}

#[test]
fn read_decisions_sets_seen_only_when_it_changed() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let who = session("s-1", Some("j1"), w.dir.path());
            let other = session("s-2", Some("j1"), w.dir.path());
            let (error, text) = w
                .call(
                    &who,
                    "record_decision",
                    json!({"kind": "build", "subject": "A", "reason": "r", "seen_version": 0}),
                )
                .await;
            assert!(!error, "{text}");
            let rowid = |agent: &str| {
                w.text(&format!(
                    "select cast(rowid as text) from meta where key = 'seen:{agent}'"
                ))
            };
            assert_eq!(rowid("s-2"), None);
            assert!(!w.call(&other, "read_decisions", json!({})).await.0);
            let first = rowid("s-2").expect("the first read sets seen");
            assert_eq!(
                w.text("select value from meta where key = 'seen:s-2'"),
                Some("1".into())
            );
            // a row that would take the next rowid: a second `insert or replace` of seen:s-2 would move it
            w.conn()
                .execute("insert into meta values ('zz', '1')", [])
                .unwrap();
            assert!(!w.call(&other, "read_decisions", json!({})).await.0);
            assert_eq!(
                rowid("s-2"),
                Some(first),
                "nothing changed: nothing written"
            );
        })
    })
    .unwrap()
}

#[test]
fn a_held_write_is_counted_and_a_good_one_clears_it() {
    saman::entry(|b| saman::block_on_current(async {
        let w = World::new(b, &[
            "insert into job (id, title, plan, repo, status, created, data) values ('j1', 'Job', null, null, 'running', 1.0, null)",
        ]);
        let who = session("s-1", Some("j1"), w.dir.path());
        let (error, text) = w
            .call(
                &who,
                "record_decision",
                json!({"kind": "build", "subject": "A", "reason": "r", "seen_version": 0}),
            )
            .await;
        assert!(!error, "{text}");
        let held = |a: &str| w.text(&format!("select value from meta where key = 'held:{a}'"));
        let stale = || {
            w.call(
                &who,
                "send_message",
                json!({"to": "user", "text": "x", "seen_version": 0}),
            )
        };
        for n in ["1", "2"] {
            let (error, text) = stale().await;
            assert!(
                !error && text.starts_with("HELD: the decision log moved on"),
                "{text}"
            );
            assert_eq!(held("s-1").as_deref(), Some(n));
        }
        let (error, text) = w
            .call(
                &who,
                "send_message",
                json!({"to": "user", "text": "x", "seen_version": 1}),
            )
            .await;
        assert!(!error, "{text}");
        assert_eq!(held("s-1").as_deref(), Some("0"));
        assert_eq!(
            w.count("select count(*) from message"),
            1,
            "a held write stored nothing"
        );
    })).unwrap()
}

/// A hub that started where it cannot open the file yet (its folder is not there): the first tool call after the
/// folder and a `work.db` are there is answered, with no schema tick between (the store asks the writer to look at the
/// file once more itself).
#[test]
fn a_work_db_made_after_the_start_is_used_by_the_next_tool_call() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("later");
            let file = folder.join("work.db");
            let db = CoordDb::spawn(b, &file);
            let hub = Arc::new(CountingHub::default());
            let coord = Arc::new(Coord::new(db, hub));
            let who = session("s-1", None, dir.path());
            let (error, text) =
                call_on(&coord, &who, "report_test", json!({"command": "make"})).await;
            assert!(error && text.contains("cannot open"), "{text}");
            eitri::fs::create_dir_all_async(&folder).await.unwrap();
            crate::seeded_work_db(b, &file, &[]);
            let (error, text) =
                call_on(&coord, &who, "report_test", json!({"command": "make"})).await;
            assert!(!error, "{text}");
            let events: i64 = urdr::open_readonly(&file)
                .unwrap()
                .query_row("select count(*) from event where kind = 'test'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(events, 1);
        })
    })
    .unwrap()
}

// ---- work_status: paged, filtered, compact ----

/// A world with plans `p01`.. whose paths and statuses are given: `(id suffix, path or None, status or None)`.
async fn world_with_plans(
    b: &saman::Blocking,
    plans: &[(&str, Option<&str>, Option<&str>)],
) -> World {
    let mut w = World::new(b, &[]);
    let stmts: Vec<String> = plans
        .iter()
        .map(|(id, path, status)| {
            let q = |v: &Option<&str>| v.map_or("null".to_owned(), |s| format!("'{s}'"));
            format!(
                "insert into node values ('plan:{id}', 'plan', 'Plan {id}', {}, 1, {}, null, 0, 'f', null, 1.0)",
                q(path),
                q(status)
            )
        })
        .collect();
    let refs: Vec<&str> = stmts.iter().map(String::as_str).collect();
    w.put_scanned(Scanned::of(&refs)).await;
    read_by_one(b, &mut w).await;
    w
}

/// Put every plan and task of W in the project of one agent, which [`work_status`] then asks as.
async fn read_by_one(b: &saman::Blocking, w: &mut World) {
    let who = agent_in(b, w, "reader", &[]).await;
    let n = w.count("select n from entity where kind = 'project'");
    w.conn()
        .execute(
            "update entity set project = ?1 where kind in ('plan', 'task')",
            [n],
        )
        .unwrap();
    w.reader = Some(who);
}

async fn work_status(w: &World, args: Value) -> Value {
    let who = w.reader.clone().unwrap_or(Identity::None);
    work_status_as(w, &who, args).await
}

/// A repository NAME in the world's folder, registered, and `plan:IDS` put in its project: an agent working there.
async fn agent_in(b: &saman::Blocking, w: &World, name: &str, ids: &[&str]) -> Identity {
    let root = eitri::fs::canonicalize_async(w.dir.path()).await.unwrap();
    let repo = root.join(name);
    plain_git(
        b,
        &root,
        &root,
        &["-c", "init.defaultBranch=main", "init", "-q", name],
    );
    crate::put_file(b, repo.join("a"), name);
    plain_git(b, &root, &repo, &["add", "a"]);
    plain_git(
        b,
        &root,
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            name,
        ],
    );
    let n = norn::project::Door::new(w.db.clone())
        .identify(&repo)
        .await
        .unwrap()
        .n;
    let conn = w.conn();
    for id in ids {
        conn.execute(
            "update entity set project = ?1 where id = ?2",
            (n, format!("plan:{id}")),
        )
        .unwrap();
    }
    session(name, None, &repo)
}

async fn work_status_as(w: &World, who: &Identity, args: Value) -> Value {
    let (error, text) = w.call(who, "work_status", args).await;
    assert!(!error, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn work_status_shows_the_plans_of_the_callers_project_only() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_plans(
                b,
                &[
                    ("a", None, None),
                    ("b", None, None),
                    ("nowhere", None, None),
                ],
            )
            .await;
            let first = agent_in(b, &w, "first", &["a"]).await;
            let second = agent_in(b, &w, "second", &["b"]).await;
            for (who, id) in [(&first, "plan:a"), (&second, "plan:b")] {
                let got = work_status_as(&w, who, json!({})).await;
                let ids: Vec<&Value> = got["plans"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| &r["id"])
                    .collect();
                assert_eq!(ids, [&json!(id)]);
            }
            let got = work_status_as(&w, &Identity::None, json!({})).await;
            assert_eq!(got["plans"], json!([]), "no project: nothing");
        })
    })
    .unwrap()
}

#[test]
fn work_status_defaults_to_plans_not_done() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_plans(
                b,
                &[
                    ("a", Some("docs/plans/a.md"), None),
                    ("b", Some("docs/plans/b.md"), Some("done")),
                    ("c", Some("docs/plans/c.md"), Some("open")),
                ],
            )
            .await;
            let got = work_status(&w, json!({})).await;
            let ids: Vec<&str> = got["plans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap())
                .collect();
            assert_eq!(ids, ["plan:a", "plan:c"]);
            let all = work_status(&w, json!({"status": "all"})).await;
            assert_eq!(all["plans"].as_array().unwrap().len(), 3);
            let done = work_status(&w, json!({"status": "done"})).await;
            assert_eq!(done["plans"].as_array().unwrap().len(), 1);
            // the compact row
            let row = &got["plans"][0];
            for k in ["id", "title", "path", "status", "counts", "steps"] {
                assert!(row.get(k).is_some(), "{k}");
            }
            for k in ["tasks", "spec", "branch", "merged", "todos", "commits"] {
                assert!(row.get(k).is_none(), "{k}");
            }
        })
    })
    .unwrap()
}

#[test]
fn work_status_pages_with_a_cursor() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let ids: Vec<String> = (0..25).map(|i| format!("p{i:02}")).collect();
            let paths: Vec<String> = ids.iter().map(|i| format!("docs/plans/{i}.md")).collect();
            let plans: Vec<(&str, Option<&str>, Option<&str>)> = ids
                .iter()
                .zip(&paths)
                .map(|(i, p)| (i.as_str(), Some(p.as_str()), None))
                .collect();
            let w = world_with_plans(b, &plans).await;
            let first = work_status(&w, json!({"limit": 10})).await;
            assert_eq!(first["plans"].as_array().unwrap().len(), 10);
            assert_eq!(first["next_cursor"], "o:10");
            let last = work_status(&w, json!({"limit": 10, "cursor": "o:20"})).await;
            assert_eq!(last["plans"].as_array().unwrap().len(), 5);
            assert!(last.get("next_cursor").is_none());
        })
    })
    .unwrap()
}

#[test]
fn work_status_path_prefix_filters() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_plans(
                b,
                &[
                    ("a", Some("docs/plans/x/a.md"), None),
                    ("b", Some("docs/plans/y/b.md"), None),
                    ("c", None, None),
                ],
            )
            .await;
            let got = work_status(&w, json!({"path_prefix": "docs/plans/x/"})).await;
            assert_eq!(got["plans"].as_array().unwrap().len(), 1);
            assert_eq!(got["plans"][0]["id"], "plan:a");
        })
    })
    .unwrap()
}

/// A plan `plan:p` at PATH with STATUS and one task per status in TASKS (`task:p#N`, under the plan).
async fn world_with_tasks(b: &saman::Blocking, path: &str, status: &str, tasks: &[&str]) -> World {
    let mut w = World::new(b, &[]);
    let mut stmts = vec![format!(
        "insert into node values ('plan:p', 'plan', 'Plan p', '{path}', 1, '{status}', null, 0, 'f', null, 1.0)"
    )];
    for (i, s) in tasks.iter().enumerate() {
        stmts.push(format!(
            "insert into node values ('task:p#{i}', 'task', 'Task {i}', null, {i}, '{s}', 'plan:p', {i}, 'f', null, 1.0)"
        ));
    }
    let refs: Vec<&str> = stmts.iter().map(String::as_str).collect();
    w.put_scanned(Scanned::of(&refs)).await;
    read_by_one(b, &mut w).await;
    w
}

/// Pattern D. The 2026-11-27 bug: tasks in review are counted as in review, apart from done and open, and every
/// status the tracker knows has its count.
#[test]
fn work_status_counts_in_review_apart_from_done() {
    saman::entry(|b| saman::block_on_current(async {
        let w = world_with_tasks(b,
            "docs/plans/p.md",
            "running",
            &[
                "done",
                "done",
                "in-review",
                "in-review",
                "in-review",
                "blocked",
                "waiting",
                "running",
                "open",
                "open",
            ],
        )
        .await;
        let got = work_status(&w, json!({})).await;
        assert_eq!(
            got["plans"][0]["counts"],
            json!({"done": 2, "in_review": 3, "blocked": 1, "waiting": 1, "running": 1, "open": 2, "all": 10}),
            "{got}"
        );
    })).unwrap()
}

/// M1 (a). The audit's case: a plan of 19 tasks, 3 done, 4 in review, 12 open. Each task is counted once, by its own
/// state, and the total is the number of tasks (a regression test: the old bug is already fixed).
#[test]
fn work_status_counts_each_task_by_its_record_state() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let tasks: Vec<&str> = std::iter::repeat_n("done", 3)
                .chain(std::iter::repeat_n("in-review", 4))
                .chain(std::iter::repeat_n("open", 12))
                .collect();
            let w = world_with_tasks(b, "docs/plans/p.md", "running", &tasks).await;
            let got = work_status(&w, json!({})).await;
            let c = &got["plans"][0]["counts"];
            assert_eq!(
                (
                    c["done"].as_u64(),
                    c["in_review"].as_u64(),
                    c["open"].as_u64(),
                    c["all"].as_u64()
                ),
                (Some(3), Some(4), Some(12), Some(19)),
                "{got}"
            );
        })
    })
    .unwrap()
}

/// Pattern D. A plan's row names its view file and its own status.
#[test]
fn work_status_shows_the_plans_view_path() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_tasks(b, "docs/plans/drgnx/p.md", "in-review", &["in-review"]).await;
            let got = work_status(&w, json!({})).await;
            let row = &got["plans"][0];
            assert_eq!(row["path"], "docs/plans/drgnx/p.md");
            assert_eq!(row["status"], "in-review");
            assert_eq!(row["counts"]["all"], 1, "{row}");
        })
    })
    .unwrap()
}

/// A plan `plan:p` with open tasks `task:/p#N` of the given estimates (days) and `blocks` links (blocker, blocked) by
/// task index.
async fn world_with_estimates(
    b: &saman::Blocking,
    estimates: &[f64],
    blocks: &[(usize, usize)],
) -> World {
    let mut w = World::new(b, &[]);
    let mut stmts = vec![
        "insert into node values ('plan:p', 'plan', 'Plan p', 'docs/plans/p.md', 1, 'open', null, 0, 'f', null, 1.0)"
            .to_owned(),
    ];
    for (i, e) in estimates.iter().enumerate() {
        stmts.push(format!(
            "insert into node values ('task:p#{i}', 'task', 'Task {i}', null, {i}, 'open', 'plan:p', {i}, 'f', \
             '{{\"estimate_days\": {e}}}', 1.0)"
        ));
    }
    for (a, b) in blocks {
        stmts.push(format!(
            "insert into edge values ('task:p#{a}', 'task:p#{b}', 'blocks', 'recorded', 'recorded')"
        ));
    }
    let refs: Vec<&str> = stmts.iter().map(String::as_str).collect();
    w.put_scanned(Scanned::of(&refs)).await;
    read_by_one(b, &mut w).await;
    w
}

/// [work tracking §5.9] A task's actual is the time a lane was working on it plus its runs' time: half a day of a lane
/// `working` on task 0 (then idle, which counts nothing) and a quarter-day run for it make 0.75 days.
#[test]
fn actual_days_sum_working_time_and_runs() {
    saman::entry(|b| saman::block_on_current(async {
        let w = world_with_estimates(b, &[1.0], &[]).await;
        let system = || urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test");
        let put = |state: norn::write::lanes::LaneState| norn::write::lanes::LanePut {
            plan: "plan:p".into(),
            name: "A".into(),
            agent: Some("a1".into()),
            branch: Some("task/a".into()),
            worktree: Some("/w/a".into()),
            base: Some("rel".into()),
            current: Some("task:/p#0".into()),
            state: Some(state),
            ..Default::default()
        };
        let p = put(norn::write::lanes::LaneState::Working);
        let lane =
            w.db.write(system(), move |tx| Ok(norn::write::lanes::put(tx, p)?))
                .await
                .unwrap();
        let p = put(norn::write::lanes::LaneState::Idle);
        w.db.write(system(), move |tx| Ok(norn::write::lanes::put(tx, p)?))
            .await
            .unwrap();
        w.db.write(system(), |tx| {
            use urdr::graph::entity::{self, EntityNew, Origin};
            let run = entity::create(
                tx,
                EntityNew {
                    id: "run:r1".into(),
                    kind: "run".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("gate".into()),
                    status: Some("passed".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"started": 20_000.0, "ended": 41_600.0, "verdict": "passed"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            let task = entity::by_id(tx.sql(), "task:/p#0")?.unwrap();
            urdr::graph::link::add(tx, run.n, "ran_for", task.n, None, Origin::Recorded, None)?;
            Ok(())
        })
        .await
        .unwrap();
        // the lane worked from 10 000 s to 53 200 s (half a day), then idled
        w.conn()
            .execute_batch(&format!(
                "update tx set at = 10000 where id = (select h.tx_from from entity_hist h join entity e on e.n = h.n \
                 where e.id = '{lane}' and h.ver = 1);
                 update tx set at = 53200 where id = (select updated_tx from entity where id = '{lane}');"
            ))
            .unwrap();
        w.at(100_000.0);
        let got = work_status(&w, json!({})).await;
        let row = &got["plans"][0];
        assert_eq!(row["estimate_days"], 1.0, "{row}");
        assert_eq!(row["actual_days"], 0.75, "{row}");
    })).unwrap()
}

/// [work tracking §5.9] The critical path is the longest chain of open tasks through `blocks`, blocker first, by
/// forecast: 0 (2 days) blocks 2 (3 days), 1 (1 day) blocks 3 (1 day), so the path is 0 then 2, of 7 days left.
#[test]
fn the_critical_path_follows_blocks_by_forecast() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_estimates(b, &[2.0, 1.0, 3.0, 1.0], &[(0, 2), (1, 3)]).await;
            let got = work_status(&w, json!({})).await;
            let row = &got["plans"][0];
            assert_eq!(
                row["critical_path"],
                json!(["task:/p#0", "task:/p#2"]),
                "{row}"
            );
            assert_eq!(row["forecast_days"], 7.0, "{row}");
        })
    })
    .unwrap()
}

#[test]
fn a_plan_without_a_path_is_null() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_plans(b, &[("a", None, None)]).await;
            let got = work_status(&w, json!({})).await;
            let rows = got["plans"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert!(rows[0].as_object().unwrap().contains_key("path"));
            assert_eq!(rows[0]["path"], Value::Null);
        })
    })
    .unwrap()
}

// ---- outside agents the user bound (MP-3) ----

/// A hub whose matrix answers GATE for every call, and which records the gate's and `exec`'s calls.
struct GateHub {
    gate: Result<(), String>,
    calls: std::sync::Mutex<Vec<String>>,
}

impl GateHub {
    fn new(gate: Result<(), String>) -> Arc<GateHub> {
        Arc::new(GateHub {
            gate,
            calls: std::sync::Mutex::default(),
        })
    }
    fn calls(&self) -> Vec<String> {
        saman::lock(&self.calls).clone()
    }
}

impl Hub for GateHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None })
    }
    fn notify(&self) {}
    fn gate(
        &self,
        actor: &str,
        _role: norn::matrix::Role,
        action: norn::matrix::Action,
        own_record: bool,
        change: norn::grants::Change,
    ) -> BoxFuture<'_, Result<(), mimir::Fail>> {
        saman::lock(&self.calls).push(format!(
            "gate {actor} {} own={own_record} {} {}",
            action.id(),
            change.method,
            change.record
        ));
        let g = self.gate.clone();
        Box::pin(async move { g.map_err(mimir::Fail::needs_user) })
    }
    fn exec(
        &self,
        sid: &str,
        method: &'static str,
        _params: Value,
    ) -> BoxFuture<'_, Result<Value, mimir::Fail>> {
        saman::lock(&self.calls).push(format!("exec {sid} {method}"));
        Box::pin(async { Ok(json!({"ok": true})) })
    }
}

/// A claude agent working in W's folder, bound there as ROLE: the user's binding is written, and the identity carries the
/// role as `mcp/attach` read it (the guard reads the binding again at each call).
async fn bound(w: &World, role: norn::matrix::Role) -> Identity {
    bound_as(w, "claude", role).await
}

/// A KIND agent working in W's folder, bound there as ROLE (see [`bound`]).
async fn bound_as(w: &World, kind: &'static str, role: norn::matrix::Role) -> Identity {
    let home = w.dir.path().to_path_buf();
    let root = home.clone();
    w.db.write(
        urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test"),
        move |tx| Ok(norn::bindings::bind(tx, kind, &root, role)?),
    )
    .await
    .unwrap();
    Identity::outside(kind, 4242, Some(1_700_000_000.0), Some(home))
        .unwrap()
        .with_role(Some(role))
}

/// Call tool NAME of LIST as the server does.
async fn call_in(
    list: &[Box<dyn mimir::Tool<verk::Ctx>>],
    coord: &Arc<Coord>,
    who: &Identity,
    name: &str,
    args: Value,
) -> (bool, String) {
    let tool = list
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    if let Err(e) = tool.check(&args) {
        return (true, e.to_string());
    }
    match tool.call(&(coord.clone(), who.clone()), args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => (false, text),
        ToolResult::Err(fail) => (true, fail.to_string()),
    }
}

/// [MP-3] The four tools a bound outside agent gets reach the hub as its own id; an unbound one is told how to be
/// bound and reaches nothing.
#[test]
fn the_outside_tools_reach_the_hub_as_a_bound_agent() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let list = verk::records::outside_tools();
            let names: Vec<&str> = list.iter().map(|t| t.name()).collect();
            assert_eq!(names, verk::outside_tool_names());
            let me = bound(&w, norn::matrix::Role::Worker).await;
            let id = me.id().unwrap().to_owned();
            let calls = [
                ("plan_read", json!({"plan": "plan:p"}), "plans/get"),
                (
                    "plan_write",
                    json!({"plan": "plan:p", "tasks": []}),
                    "plans/write",
                ),
                ("records_read", json!({"record": "spec:s"}), "records/read"),
                (
                    "records_write",
                    json!({"record": "spec:s", "kind": "spec", "base_version": 1}),
                    "records/write",
                ),
            ];
            for (tool, args, method) in calls.clone() {
                let (error, text) = call_in(&list, &coord, &me, tool, args).await;
                assert!(!error, "{tool}: {text}");
                assert_eq!(hub.calls().last().unwrap(), &format!("exec {id} {method}"));
            }
            // a kind the user did not bind in this folder (the role is read from the binding at each call)
            let unbound = Identity::outside(
                "codex",
                4243,
                Some(1_700_000_000.0),
                Some(w.dir.path().into()),
            )
            .unwrap();
            let before = hub.calls().len();
            for (tool, args, _) in calls {
                let (error, text) = call_in(&list, &coord, &unbound, tool, args).await;
                assert!(
                    error
                        && text.starts_with(&format!(
                            "{tool} needs the user's binding for codex agents"
                        )),
                    "{tool}: {text}"
                );
            }
            assert_eq!(
                hub.calls().len(),
                before,
                "an unbound agent reaches no hub method"
            );
        })
    })
    .unwrap()
}

/// [MP-3] A bound outside agent's decision is proposed, names its origin (from-brief or needs-user) and its sources,
/// and passes the matrix's `graph.change` (its own record unless it replaces one); the author is its id.
#[test]
fn record_decision_of_a_bound_outside_agent_is_proposed_with_sources() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let me = bound(&w, norn::matrix::Role::Worker).await;
            let base = json!({"kind": "build", "subject": "s", "reason": "r", "seen_version": 0});
            let with = |extra: Value| {
                let mut v = base.clone();
                v.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                v
            };
            let src = json!([{"path": "docs/specs/x.md"}]);
            for (args, says) in [
                (
                    with(json!({"origin": "own", "sources": src})),
                    "from-brief or needs-user",
                ),
                (with(json!({"sources": src})), "from-brief or needs-user"),
                (with(json!({"origin": "from-brief"})), "names its sources"),
                (
                    with(json!({"origin": "from-brief", "sources": []})),
                    "names its sources",
                ),
                (
                    with(json!({"origin": "from-brief", "sources": src, "task": "j1#1"})),
                    "task j1#1 is a drgnx job's task",
                ),
            ] {
                let (error, text) = call_on(&coord, &me, "record_decision", args.clone()).await;
                assert!(error && text.contains(says), "{args}: {text}");
            }
            assert_eq!(w.count("select count(*) from decision"), 0);
            assert!(hub.calls().is_empty(), "{:?}", hub.calls());
            let (error, text) = call_on(
                &coord,
                &me,
                "record_decision",
                // a worker's own decision comes from its brief (`needs-user` is the manager's: work tracking §5.8)
                with(json!({"origin": "from-brief", "sources": src})),
            )
            .await;
            assert!(!error, "{text}");
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap()["status"],
                "proposed"
            );
            assert_eq!(
                w.text("select author || ':' || status from decision"),
                Some(format!("{}:proposed", me.id().unwrap()))
            );
            assert_eq!(
                hub.calls(),
                [format!(
                    "gate {} graph.change own=true record_decision a new decision",
                    me.id().unwrap()
                )]
            );
            // it replaces only its own decisions (review finding): another's, or a number nothing has, is refused before the
            // matrix is asked
            let no = GateHub::new(Err("the matrix asks the user first (card 3)".into()));
            let coord = Arc::new(Coord::new(w.db.clone(), no.clone()));
            let (error, text) = call_on(
            &coord,
            &me,
            "record_decision",
            with(
                json!({"origin": "from-brief", "sources": src, "replaces": 99, "seen_version": 1}),
            ),
        )
        .await;
            assert!(
                error && text.starts_with("an outside agent replaces only its own decisions"),
                "{text}"
            );
            assert!(no.calls().is_empty(), "{:?}", no.calls());
            // replacing its own decision #1 is its own record: the gate is asked with own=true, and its refusal is the answer
            let (error, text) = call_on(
            &coord,
            &me,
            "record_decision",
            with(json!({"origin": "from-brief", "sources": src, "replaces": 1, "seen_version": 1})),
        )
        .await;
            assert_eq!(
                (error, text.as_str()),
                (true, "the matrix asks the user first (card 3)")
            );
            assert_eq!(
                no.calls(),
                [format!(
                    "gate {} graph.change own=true record_decision decision #1",
                    me.id().unwrap()
                )]
            );
            assert_eq!(w.count("select count(*) from decision"), 1);
        })
    })
    .unwrap()
}

/// A decision's arguments: the user's words as its source (`said`) besides ORIGIN.
fn users_decision(origin: &str) -> Value {
    json!({"kind": "build", "subject": "one worktree per plan", "reason": "the user said so",
           "seen_version": 0, "origin": origin,
           "sources": [{"said": "one worktree per plan, kept for its whole life"}]})
}

/// [work tracking §5.8] The manager records what the user decided (`origin: needs-user`, the user's words its source):
/// proposed, with the words kept; without the user's words it is refused.
#[test]
fn the_manager_records_a_users_decision_as_proposed() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let me = bound(&w, norn::matrix::Role::Manager).await;
            let (error, text) = call_on(
                &coord,
                &me,
                "record_decision",
                json!({"kind": "build", "subject": "s", "reason": "r", "seen_version": 0,
                   "origin": "needs-user", "sources": [{"path": "docs/x.md"}]}),
            )
            .await;
            assert!(error && text.contains("the user's words"), "{text}");
            let (error, text) =
                call_on(&coord, &me, "record_decision", users_decision("needs-user")).await;
            assert!(!error, "{text}");
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap()["status"],
                "proposed"
            );
            assert_eq!(
            w.text(
                "select json_extract(data, '$.sources[0].said') from entity where kind = 'decision'"
            ),
            Some("one worktree per plan, kept for its whole life".into())
        );
            assert_eq!(
                w.text("select json_extract(data, '$.origin') from entity where kind = 'decision'"),
                Some("needs-user".into())
            );
        })
    })
    .unwrap()
}

/// [work tracking §5.8] Only the manager records the user's decisions: a bound worker's `needs-user` is refused and
/// writes nothing, its `from-brief` still records.
#[test]
fn a_worker_cannot_record_needs_user() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let me = bound(&w, norn::matrix::Role::Worker).await;
            let (error, text) =
                call_on(&coord, &me, "record_decision", users_decision("needs-user")).await;
            assert!(error && text.contains("only the manager"), "{text}");
            assert_eq!(w.count("select count(*) from decision"), 0);
            assert!(hub.calls().is_empty(), "{:?}", hub.calls());
            let (error, text) =
                call_on(&coord, &me, "record_decision", users_decision("from-brief")).await;
            assert!(!error, "{text}");
            assert_eq!(w.count("select count(*) from decision"), 1);
        })
    })
    .unwrap()
}

/// A bound outside agent's `claim_task`, `update_task` and `complete_task` ask the matrix first and write nothing when
/// it refuses; `report_submit` still refuses it as an unbound one.
#[test]
fn the_task_tools_of_a_bound_outside_agent_ask_the_matrix_first() {
    saman::entry(|b| saman::block_on_current(async {
        let w = World::new(b, &[
            "insert into job (id, title, plan, repo, status, created, data) values ('j1', 'Job', null, null, 'running', 1.0, null)",
            "insert into jtask (id, job, n, title, role, status) values ('j1#1', 'j1', 1, 'One', 'implement', 'ready')",
        ]);
        let asks = "the matrix asks the user first (card 7)";
        let hub = GateHub::new(Err(asks.into()));
        let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
        let me = bound(&w, norn::matrix::Role::Manager).await;
        for (name, args) in [
            ("claim_task", json!({"task": "j1#1", "seen_version": 0})),
            (
                "update_task",
                json!({"task": "j1#1", "status": "running", "seen_version": 0}),
            ),
            ("complete_task", json!({"task": "j1#1", "seen_version": 0})),
        ] {
            let (error, text) = call_on(&coord, &me, name, args).await;
            assert_eq!((error, text), (true, asks.to_owned()), "{name}");
        }
        let reports = verk::reports::tools();
        let (error, text) = call_in(
            &reports,
            &coord,
            &me,
            "report_submit",
            json!({"tip": "0123456789abcdef0123456789abcdef01234567"}),
        )
        .await;
        assert!(
            error && text.starts_with("report_submit ends a drgnx job's task"),
            "{text}"
        );
        assert_eq!(w.written(), 0);
        // each of the three asked the matrix first
        assert_eq!(hub.calls().len(), 3, "{:?}", hub.calls());
    })).unwrap()
}

#[test]
fn work_status_refuses_a_limit_outside_1_to_50() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = world_with_plans(b, &[("a", None, None)]).await;
            for limit in [51, 0] {
                let (error, text) = w
                    .call(&Identity::None, "work_status", json!({"limit": limit}))
                    .await;
                assert!(error && text.contains("limit"), "{limit}: {text}");
            }
            let (ok, _) = w
                .call(&Identity::None, "work_status", json!({"limit": 50}))
                .await;
            assert!(!ok);
        })
    })
    .unwrap()
}

/// A git that answers a repository of its own for any folder, and holds every call while the gate is shut; the calls
/// it was asked, as `ARGS`.
struct HeldGit {
    note: Arc<tokio::sync::Notify>,
    open: tokio::sync::watch::Sender<bool>,
    asked: Arc<std::sync::Mutex<Vec<String>>>,
}

impl HeldGit {
    fn new(open: bool) -> (HeldGit, verk::gitfacts::GitRun) {
        let (tx, rx) = tokio::sync::watch::channel(open);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let note = Arc::new(tokio::sync::Notify::new());
        let ping = note.clone();
        let run: verk::gitfacts::GitRun = Arc::new(move |dir, args| {
            let (mut rx, log, ping) = (rx.clone(), log.clone(), ping.clone());
            Box::pin(async move {
                let what = args.join(" ");
                saman::lock(&log).push(what.clone());
                ping.notify_one();
                rx.wait_for(|open| *open).await.ok()?;
                Some(match what.as_str() {
                    "rev-parse --show-toplevel" => dir.display().to_string(),
                    "rev-parse HEAD" => "abc123".into(),
                    _ => "main".into(),
                })
            })
        });
        (
            HeldGit {
                note,
                open: tx,
                asked,
            },
            run,
        )
    }

    fn count(&self, what: &str) -> usize {
        let asked = saman::lock(&self.asked);
        asked.iter().filter(|a| *a == what).count()
    }
}

/// Registers agent AGENT as `hello` does, in the repository folder HOME.
async fn hello_in(coord: &Arc<Coord>, agent: &str, home: &Path) -> (bool, String) {
    call_on(coord, &session(agent, None, home), "hello", json!({})).await
}

#[test]
fn hello_reads_git_at_each_call_and_keeps_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let home = eitri::fs::canonicalize_async(w.dir.path())
                .await
                .unwrap()
                .join("repo");
            eitri::fs::create_dir_all_async(&home).await.unwrap();
            let (git, run) = HeldGit::new(true);
            let coord = Arc::new(World::coord_on(&w.db, &w.hub, &w.time).with_git(run));
            let (error, text) = hello_in(&coord, "s-1", &home).await;
            assert!(!error, "{text}");
            assert!(text.contains("abc123"), "the base from git: {text}");
            let (error, text) = hello_in(&coord, "s-2", &home).await;
            assert!(!error && text.contains("abc123"), "{text}");
            // each hello asked git itself: nothing was kept from the first
            assert_eq!(git.count("rev-parse --show-toplevel"), 2, "{:?}", git.asked);
        })
    })
    .unwrap();
}

#[test]
fn a_hello_waits_for_git_and_answers_when_it_does() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let home = eitri::fs::canonicalize_async(w.dir.path())
                .await
                .unwrap()
                .join("repo");
            eitri::fs::create_dir_all_async(&home).await.unwrap();
            let (git, run) = HeldGit::new(false);
            let coord = Arc::new(World::coord_on(&w.db, &w.hub, &w.time).with_git(run));
            // git is held until it is asked, so the hello waits for it; then it is let go
            let release = async {
                git.note.notified().await;
                git.open.send(true).unwrap();
            };
            let (a, ()) = tokio::join!(hello_in(&coord, "s-1", &home), release);
            assert!(!a.0 && a.1.contains("abc123"), "{a:?}");
        })
    })
    .unwrap();
}

// ---- the guard's role rule (the tool table's `writes`) ----

/// Call tool NAME of the tools the hub serves (today's list and the outside pool) with ARGS, without the schema check:
/// the guard's role rule runs before the arguments are read, so an empty object reaches it.
async fn call_raw(coord: &Arc<Coord>, who: &Identity, name: &str, args: Value) -> (bool, String) {
    let mut all = tools();
    all.extend(verk::records::outside_pool());
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    match tool.call(&(coord.clone(), who.clone()), args).await {
        ToolResult::Ok { text, .. } | ToolResult::Rich { text, .. } => (false, text),
        ToolResult::Err(fail) => (true, fail.to_string()),
    }
}

/// [Doc A §3, F1] An outside agent bound as `chat` is refused every tool that changes a record of the project, with
/// the role's text, before the tool's body runs (nothing is written, the matrix is not asked); no read, report,
/// question or message is refused for its role.
#[test]
fn a_chat_binding_is_refused_every_write_and_keeps_every_read() {
    use verk::table::{TOOL_TABLE, Writes};
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let chat = bound(&w, norn::matrix::Role::Chat).await;
            for r in TOOL_TABLE.iter().filter(|r| r.tier.is_some()) {
                let before = w.written();
                // a body with many ops (`change`, `tx`) is called with the op of the row
                let args = if matches!(r.name, "change" | "tx") {
                    json!({"op": r.op})
                } else {
                    json!({})
                };
                let (error, text) = call_raw(&coord, &chat, r.name, args).await;
                let refused = text.contains(verk::guard::CHAT_CHANGES_NO_RECORD)
                    || text.contains(verk::guard::MANAGERS_ONLY);
                match r.writes {
                    Writes::BoundNotChat | Writes::Manager => {
                        assert!(error && refused, "{}: {text}", r.name);
                        assert!(
                            text.contains("chat"),
                            "{}: the role is named: {text}",
                            r.name
                        );
                        assert_eq!(
                            w.written(),
                            before,
                            "{}: a refused write wrote nothing",
                            r.name
                        );
                    }
                    Writes::None | Writes::Any | Writes::Bound => {
                        assert!(!refused, "{} is open to a chat: {text}", r.name);
                    }
                }
            }
            assert!(
                !hub.calls().iter().any(|c| c.starts_with("gate")),
                "the matrix is never asked for a refused call: {:?}",
                hub.calls()
            );
        })
    })
    .unwrap()
}

/// [Doc A §3] A tool open to bound agents, called by an unbound one, is refused with the bind command to ask the user
/// for; a report stays open to it.
#[test]
fn an_unbound_caller_is_told_the_bind_command() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let unbound = Identity::outside(
                "codex",
                4243,
                Some(1_700_000_000.0),
                Some(w.dir.path().into()),
            )
            .unwrap();
            for name in [
                "settings_change",
                "task_write",
                "memory_write",
                "dispatch",
                "queue_write",
            ] {
                let (error, text) = call_raw(&coord, &unbound, name, json!({})).await;
                assert!(
                    error && text.contains("drgnx outside bind --kind codex"),
                    "{name}: {text}"
                );
            }
            let (_, text) = call_raw(&coord, &unbound, "report_test", json!({})).await;
            assert!(!text.contains("drgnx outside bind"), "{text}");
        })
    })
    .unwrap()
}

/// [Doc A §3 step 4] The guard lets a bound worker's `complete_task` through, and the matrix still decides: its Ask is
/// the answer, and nothing is written.
#[test]
fn the_guard_never_widens_the_matrix() {
    saman::entry(|b| saman::block_on_current(async {
        let w = World::new(b, &[
            "insert into job (id, title, plan, repo, status, created, data) values ('j1', 'Job', null, null, 'running', 1.0, null)",
            "insert into jtask (id, job, n, title, role, status) values ('j1#1', 'j1', 1, 'One', 'implement', 'ready')",
        ]);
        let asks = "the matrix asks the user first (card 9)";
        let hub = GateHub::new(Err(asks.into()));
        let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
        let me = bound(&w, norn::matrix::Role::Worker).await;
        let before = w.written();
        let (error, text) = call_on(
            &coord,
            &me,
            "complete_task",
            json!({"task": "j1#1", "seen_version": 0}),
        )
        .await;
        assert_eq!((error, text.as_str()), (true, asks));
        assert_eq!(hub.calls().len(), 1, "{:?}", hub.calls());
        assert!(hub.calls()[0].contains("task.done"), "{:?}", hub.calls());
        assert_eq!(w.written(), before);
    })).unwrap()
}

/// [Doc A §7] `record_decision` with `origin: needs-user` is the manager's only (the rule that stays in the body): an
/// unbound, a chat and a worker caller are refused, a manager records it; another origin is recorded for a worker and
/// a manager and refused for a chat. The role is the binding's as read at the call, not the one the bridge carries.
#[test]
fn only_a_manager_records_the_users_words() {
    use norn::matrix::Role;
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = World::new(b, &[]);
            let hub = GateHub::new(Ok(()));
            let coord = Arc::new(Coord::new(w.db.clone(), hub.clone()));
            let worker = bound_as(&w, "claude", Role::Worker).await;
            let chat = bound_as(&w, "zed", Role::Chat).await;
            let manager = bound_as(&w, "opencode", Role::Manager).await;
            let unbound = Identity::outside(
                "codex",
                4243,
                Some(1_700_000_000.0),
                Some(w.dir.path().into()),
            )
            .unwrap();
            // a bridge that says manager is a worker when the binding says worker
            let claims = worker.clone().with_role(Some(Role::Manager));
            for who in [&unbound, &chat, &worker, &claims] {
                let (error, text) =
                    call_on(&coord, who, "record_decision", users_decision("needs-user")).await;
                assert!(error, "{who:?}: {text}");
            }
            assert_eq!(w.count("select count(*) from decision"), 0);
            let (error, text) = call_on(
                &coord,
                &manager,
                "record_decision",
                users_decision("needs-user"),
            )
            .await;
            assert!(!error, "{text}");
            // each write reads the version the one before it answered (a stale one is held, not written)
            let version =
                |text: &str| serde_json::from_str::<Value>(text).unwrap()["version"].clone();
            let mut seen = version(&text);
            for who in [&worker, &manager] {
                let mut args = users_decision("from-brief");
                args["seen_version"] = seen.clone();
                let (error, text) = call_on(&coord, who, "record_decision", args).await;
                assert!(!error, "{who:?}: {text}");
                seen = version(&text);
            }
            let (error, text) = call_on(
                &coord,
                &chat,
                "record_decision",
                users_decision("from-brief"),
            )
            .await;
            assert!(
                error && text.contains(verk::guard::CHAT_CHANGES_NO_RECORD),
                "{text}"
            );
            assert_eq!(w.count("select count(*) from decision"), 3);
        })
    })
    .unwrap()
}

/// Every op returns only error codes that its row lists, and a read lists no conflict.
#[test]
fn each_op_returns_only_the_codes_its_row_lists() {
    saman::entry(|b| {
        saman::block_on_current(async {
            use mimir::Code;
            use verk::table::{TOOL_TABLE, Writes};
            for r in TOOL_TABLE {
                assert!(
                    r.codes.contains(&Code::InvalidArguments),
                    "{}",
                    r.served_as()
                );
                assert_eq!(
                    r.codes.contains(&Code::Conflict),
                    !matches!(r.writes, Writes::None),
                    "{}",
                    r.served_as()
                );
            }
            let w = World::new(b, &[]);
            let mut bodies = tools();
            bodies.extend(verk::manager_tools());
            bodies.extend(verk::pair_tools());
            let callers = [
                Identity::None,
                Identity::Session {
                    agent: "ada".into(),
                    sid: "s1".into(),
                    profile: None,
                    job: None,
                    task: None,
                    home: w.dir.path().to_path_buf(),
                },
                bound(&w, norn::matrix::Role::Worker).await,
            ];
            let mut wrong = Vec::new();
            for body in &bodies {
                // a body with ops of its own (`code`, `change`, `tx`) has no one row
                let Some(row) = verk::table::row_of(body.name()) else {
                    continue;
                };
                for args in [json!({}), json!({"no_such_key": 1})] {
                    for who in &callers {
                        if body.check(&args).is_err() {
                            continue;
                        }
                        let ctx = (w.coord.clone(), who.clone());
                        if let ToolResult::Err(fail) = body.call(&ctx, args.clone()).await
                            && !row.codes.contains(&fail.code)
                        {
                            wrong.push(format!("{}: {} {fail}", body.name(), fail.code.word()));
                        }
                    }
                }
            }
            assert_eq!(wrong, Vec::<String>::new());
        })
    })
    .unwrap()
}
