//! The session rows that build a hub front or open the streams as the edit history: they stay with the hub.

use super::*;
use crate::front::Front;
use einherjar::history::Landing;
use runstav::methods::hub::EnvVar;
use runstav::methods::timeline::StepClass;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// git ARGS in DIR (no user config), asserted to succeed: one blocking hop.
async fn git_at(dir: &std::path::Path, args: &[&str]) {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let ok = crate::clock::blocking(move |b| {
        crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(&args)
            .current_dir(&dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status(b)
            .unwrap()
            .success()
    })
    .await
    .unwrap();
    assert!(ok, "git failed");
}

#[test]
fn editor_endpoint_is_dropped() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f: Front = crate::runner::graph_plan_tests::front(dir.path()).await;
        let fr = &f;
        let names = move |list: Value| async move {
            fr.settings
                .set_overrides(
                    None,
                    vec![crate::settings::overrides::Override {
                        name: "agents.start-env-names".into(),
                        value: list,
                        source: "test".into(),
                    }],
                )
                .await
                .unwrap();
        };
        let vars = |v: Value| -> Vec<EnvVar> { serde_json::from_value(v).unwrap() };
        // listed or not, the endpoint's two names are the hub's: an editor's values are dropped, the rest goes on
        names(json!([
            "PLAYWRIGHT_MCP_CDP_ENDPOINT",
            "DRGNX_BROWSER_CDP",
            "FOO"
        ]))
        .await;
        let env = vars(json!([
            {"name": "PLAYWRIGHT_MCP_CDP_ENDPOINT", "value": "ws://127.0.0.1:1/devtools/browser/x"},
            {"name": "DRGNX_BROWSER_CDP", "value": "ws://elsewhere"},
            {"name": "FOO", "value": "1"}
        ]));
        assert_eq!(
            module_env(&f, Some(env.as_slice())).unwrap(),
            [("FOO".to_string(), "1".to_string())]
        );
        names(json!([])).await;
        let env = vars(json!([{"name": "DRGNX_BROWSER_CDP", "value": "ws://elsewhere"}]));
        assert!(module_env(&f, Some(env.as_slice())).unwrap().is_empty());
        f.end_now().await;
    })
}

/// A streams service in DIR with the checkout WORK opened by an editor on `main`, and the sessions' port on it.
async fn streams_in(
    dir: &std::path::Path,
    work: &std::path::Path,
) -> (
    Arc<laekr::streams::Service>,
    Arc<dyn einherjar::history::EditHistory>,
) {
    let at = dir.join("streams");
    let svc = Arc::new(
        crate::clock::blocking(move |b| {
            laekr::streams::Service::open(b, &at, straumr::Bus::new(straumr::Limits::default()))
        })
        .await
        .unwrap()
        .unwrap(),
    );
    svc.open_project(work, "main").await.unwrap();
    let sessions: Arc<dyn einherjar::history::EditHistory> = Arc::new(
        laekr::streams::Sessions::new(svc.clone(), Arc::new(|_| false)),
    );
    (svc, sessions)
}

#[test]
fn an_edit_step_anchors_the_history_record_of_its_write() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        eitri::fs::create_dir_all_async(&work).await.unwrap();
        eitri::fs::create_dir_all_async(dir.path().join("state"))
            .await
            .unwrap();
        git_at(&work, &["init", "-q", "-b", "main"]).await;
        eitri::fs::write_async(work.join("a.txt"), "one\n")
            .await
            .unwrap();
        git_at(&work, &["add", "."]).await;
        git_at(&work, &["commit", "-q", "-m", "base"]).await;
        let (_svc, sessions) = streams_in(dir.path(), &work).await;
        let cause = spor::Cause {
            session: Some("a1".into()),
            ..Default::default()
        };
        let (s, at, db_file) = (sessions.clone(), work.clone(), dir.path().join("work.db"));
        let (made, db) = crate::clock::blocking(move |b| {
            let tree = s.of_tree(b, &at).expect("a checkout the editor opened");
            tree.on_agent_write(b, "a.txt", b"one\ntwo\n", "a1", cause, &Landing::landed())
                .unwrap();
            let made = tree
                .newest_caused(b, "a1", 11.0, None)
                .expect("the write is a take of the session");
            (made, norn::store::CoordDb::spawn(b, db_file))
        })
        .await
        .unwrap();
        let writer = crate::coord::Writer {
            db,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: work.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: Some(sessions),
        };
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        for (kind, end) in [("edit", 11.0), ("read", 12.0)] {
            tx.send(ClosedStep {
                open: OpenStep {
                    class: StepClass::Tool,
                    start: end - 0.5,
                    tool: Some(format!("{kind} a.txt")),
                    tool_kind: Some(kind.into()),
                    tool_id: None,
                    message_id: None,
                    key: 0,
                    mcp: false,
                    parent_tool: None,
                },
                end,
                turn_id: None,
                tokens_in: 1,
                tokens_out: 1,
                cache_read: 0,
                cache_write: 0,
                cost: None,
                detail: None,
                command: None,
                context: None,
                before: None,
                mark: None,
                call_end: None,
                diffs: Vec::new(),
                earlier: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        let edit = seen.recv().await.unwrap().step;
        let read = seen.recv().await.unwrap().step;
        assert_eq!(edit.history_op, Some(made as u64));
        assert!(edit.revertible);
        assert_eq!(read.history_op, None, "a read step anchors no record");
    })
}

#[test]
fn an_edit_step_rescans_the_files_it_named() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        eitri::fs::create_dir_all_async(&work).await.unwrap();
        eitri::fs::create_dir_all_async(dir.path().join("state"))
            .await
            .unwrap();
        git_at(&work, &["init", "-q", "-b", "main"]).await;
        eitri::fs::write_async(work.join("a.txt"), "one\n")
            .await
            .unwrap();
        git_at(&work, &["add", "."]).await;
        git_at(&work, &["commit", "-q", "-m", "base"]).await;
        let (svc, sessions) = streams_in(dir.path(), &work).await;
        // the hub's own write of a.txt, then the file on disk
        let cause = spor::Cause {
            session: Some("a1".into()),
            ..Default::default()
        };
        let (s, at) = (sessions.clone(), work.clone());
        crate::clock::blocking(move |b| {
            s.of_tree(b, &at)
                .expect("a checkout the editor opened")
                .on_agent_write(b, "a.txt", b"one\ntwo\n", "a1", cause, &Landing::landed())
                .unwrap();
        })
        .await
        .unwrap();
        eitri::fs::write_async(work.join("a.txt"), "one\ntwo\n")
            .await
            .unwrap();
        // the agent's own edit tool wrote note.txt in its process: the hub never saw it (its time is after the session's
        // start, whenever the step loop makes its port)
        eitri::fs::write_async(work.join("note.txt"), "new\n")
            .await
            .unwrap();
        let later = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs_f64(crate::clock::wall_secs() + 3600.0);
        eitri::fs::open_async(work.join("note.txt"))
            .await
            .unwrap()
            .set_modified(later)
            .unwrap();
        let writer = crate::coord::Writer {
            db: crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: work.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: Some(sessions),
        };
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        let (claimed, rx_claimed) = tokio::sync::mpsc::unbounded_channel();
        crate::clock::spawn_untracked(module_path!(), claim_steps(rx, claimed, ctx.clone(), None));
        crate::clock::spawn_untracked(module_path!(), write_steps(rx_claimed, sink, ctx, None));
        // the step names note.txt as the mock does (relative) and a.txt as Claude does (absolute, in a diff)
        let abs = work.join("a.txt").to_string_lossy().into_owned();
        tx.send(ClosedStep {
            open: OpenStep {
                class: StepClass::Tool,
                start: 11.0,
                tool: Some("Edit note.txt".into()),
                tool_kind: Some("edit".into()),
                tool_id: None,
                message_id: None,
                key: 0,
                mcp: false,
                parent_tool: None,
            },
            end: 11.5,
            turn_id: None,
            tokens_in: 1,
            tokens_out: 1,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: Some(norn::write::work::StepDetail {
                path: Some("note.txt".into()),
                ..Default::default()
            }),
            command: None,
            context: None,
            before: None,
            mark: None,
            call_end: None,
            diffs: vec![(abs, Some("one\n".into()), "one\ntwo\n".into())],
            earlier: Vec::new(),
            cell: None,
        })
        .unwrap();
        seen.recv().await.unwrap();
        let base = |p: &str| (p == "a.txt").then(|| "one\n".to_string());
        let files = svc
            .call(move |b, st| {
                let main = repo_branch_of(st, "main");
                laekr::streams::work::branch_edits(b, st, &main, &base)
            })
            .await
            .unwrap()
            .unwrap();
        let got: Vec<(&str, bool)> = files
            .iter()
            .map(|f| (f.path.as_str(), f.untracked))
            .collect();
        assert!(got.contains(&("note.txt", true)), "{got:?}");
        assert!(got.contains(&("a.txt", false)), "{got:?}");
        let takes = svc
            .call(|b, st| {
                let s = st.trunk(&repo_branch_of(st, "main"))?;
                st.takes(b, s)
            })
            .await
            .unwrap()
            .unwrap();
        // the disk's text before the session's first write is a take of its own, with no session: left out
        let by_session = takes
            .iter()
            .filter(|t| t.cause.session.as_deref() == Some("a1"))
            .count();
        assert!(
            by_session >= 1 && takes.len() == 3,
            "the hub's write once, the outside file once, the first disk text once: {takes:?}"
        );
    })
}

/// The key of branch `name` as the one repository of this test has a trunk of it.
fn repo_branch_of(st: &spor::Store, name: &str) -> spor::RepoBranch {
    let trunk = st
        .streams()
        .unwrap()
        .into_iter()
        .find(|s| s.branch.as_deref() == Some(name))
        .expect("a trunk of that branch");
    spor::RepoBranch {
        repo: trunk.repo.expect("its repository"),
        name: name.to_owned(),
    }
}

/// The user's edits of a file that the deny list keeps from agents are not in the give, and neither is its name; with a
/// list that cannot be read, no edit is.
#[test]
fn a_give_holds_nothing_of_a_denied_file() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (work, list) = (
            d.path().join("work"),
            d.path().join("config/personal-notes-deny.json"),
        );
        let denied = serde_json::json!({"version": 1, "entries": [
            {"kind": "file", "path": work.join("secret.md")}]})
        .to_string();
        let at = d.path().to_owned();
        let (write, work_) = (list.clone(), work.clone());
        let f = crate::clock::blocking(move |b| {
            for dir in [at.join("hub"), at.join("config"), work_] {
                eitri::fs::create_dir_all(b, dir).unwrap();
            }
            eitri::replace_file(b, &write, denied.as_bytes()).unwrap();
            crate::runner::effects::tests::graph_front_in(b, &at)
        })
        .await
        .unwrap();
        f.start_owners();
        let diff = "diff --git a/secret.md b/secret.md\n@@ -1 +1 @@\n+HIDDEN\n\
                    diff --git a/open.md b/open.md\n@@ -1 +1 @@\n+SHOWN\n";
        let q = einherjar::wheel::give_allowed(Some(&f), &work, diff, &[], "").await;
        assert!(q.text.contains("+SHOWN"), "{}", q.text);
        assert!(q.text.contains(einherjar::wheel::KEPT), "{}", q.text);
        assert!(
            !q.text.contains("HIDDEN") && !q.text.contains("secret"),
            "{}",
            q.text
        );
        let write = list.clone();
        crate::clock::blocking(move |b| eitri::replace_file(b, &write, b"{ not json").unwrap())
            .await
            .unwrap();
        let q = einherjar::wheel::give_allowed(Some(&f), &work, diff, &[], "").await;
        assert!(
            !q.text.contains("SHOWN") && !q.text.contains("open.md"),
            "{}",
            q.text
        );
        assert!(q.text.contains(einherjar::wheel::KEPT), "{}", q.text);
        f.end_now().await;
    })
}

/// One pass of the plan run JOB, and the work it started done.
async fn pass(
    front: &std::sync::Arc<dyn stjorn::host::Host>,
    hooks: &crate::runner::review::PlanHooks,
    job: &str,
) {
    use crate::runner::Hooks;
    hooks.tick(front, job).await;
    skuld::wait_until_async("the pass's work", 60, || async {
        hooks.idle().then_some(())
    })
    .await;
}

/// A clash whose reviewer cannot be asked for: the task goes on, the reason and the user's question are written once,
/// and when the list is right again a reviewer gets the question.
#[test]
fn a_held_clash_waits_on_its_card_until_the_list_is_right() {
    const JOB: &str = "job-20261103-100000";
    saman::block_on_current(async move {
        let fx = super::attach_tests::Fx::open_with_graph(
            r#"agents.routes = { review = "mock-claude" }"#,
        )
        .await;
        fx.front.refresh_settings().await;
        let (repo, list) = (
            fx.work(),
            fx.dir.path().join("config/personal-notes-deny.json"),
        );
        let (r, l) = (repo.clone(), list.clone());
        let head = crate::clock::blocking(move |b| {
            let git = |args: &[&str]| {
                let out = crate::proc::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .current_dir(&r)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_SYSTEM", "/dev/null")
                    .output(b)
                    .unwrap();
                assert!(out.status.success(), "git {args:?}");
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            };
            git(&["init", "-q", "-b", "main"]);
            git(&["commit", "-q", "--allow-empty", "-m", "init"]);
            git(&["branch", &format!("job/{JOB}")]);
            eitri::replace_file(b, &l, b"{ broken").unwrap();
            git(&["rev-parse", "HEAD"])
        })
        .await
        .unwrap();
        let (r, task) = (repo.to_string_lossy().into_owned(), format!("{JOB}#1"));
        let card = fx
            .front
            .writer
            .write(&crate::runner::user(), "coord/job-create", move |tx| {
                norn::write::jobs::job_create(
                    tx,
                    norn::write::jobs::NewJob {
                        id: JOB.into(),
                        title: "t".into(),
                        plan: None,
                        repo: Some(r.clone()),
                        tasks: vec![norn::write::jobs::NewTask {
                            n: 1,
                            title: "one".into(),
                            role: None,
                            deps: Vec::new(),
                        }],
                        data: None,
                    },
                    1.0,
                )?;
                let data = serde_json::json!({"bases": {task.clone(): head.clone()}});
                norn::write::jobs::job_set(tx, JOB, Some("running"), Some(&data), 2.0)?;
                norn::write::cards::card_create(
                    tx,
                    norn::write::cards::NewCard {
                        job: Some(JOB.into()),
                        task: None,
                        kind: Some("clash".into()),
                        title: Some("two tasks change one file".into()),
                        data: Some(serde_json::json!({"key": "k", "files": ["a.rs"], "sides": []})),
                    },
                    3.0,
                )
            })
            .await
            .unwrap();
        // the card's columns and the task's status
        let read = || {
            fx.front.writer.db.read(move |c| {
                Ok(c.query_row(
                    "select json_extract(data, '$.held'), json_extract(data, '$.asks'), tx, \
                     (select status from jtask where job = card.job), \
                     (select count(*) from card where title like '%has no clash reviewer%') \
                     from card where id = ?1",
                    [card],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )?)
            })
        };
        let host: std::sync::Arc<dyn stjorn::host::Host> = fx.front.clone();
        let hooks = crate::runner::review::PlanHooks::default();
        let status = read().await.unwrap().3;
        for _ in 0..3 {
            pass(&host, &hooks, JOB).await;
        }
        let (held, asks, _, after, cards) = read().await.unwrap();
        assert!(held.is_some(), "the reason is on the clash's card");
        assert_eq!((asks, after, cards), (None, status, 1));
        let discuss = serde_json::from_value(
            serde_json::json!({"card": card, "action": "discuss", "arg": "WHYBOTH"}),
        )
        .unwrap();
        crate::runner::review::card_act(&*host, &crate::runner::user(), discuss)
            .await
            .unwrap();
        let (_, asks, tx, ..) = read().await.unwrap();
        assert_eq!(asks.as_deref(), Some("WHYBOTH"));
        for _ in 0..2 {
            pass(&host, &hooks, JOB).await;
        }
        let (_, asks, later, ..) = read().await.unwrap();
        assert_eq!(
            (asks.as_deref(), later),
            (Some("WHYBOTH"), tx),
            "written once"
        );
        crate::clock::blocking(move |b| {
            eitri::replace_file(b, &list, br#"{"version":1,"entries":[]}"#).unwrap()
        })
        .await
        .unwrap();
        pass(&host, &hooks, JOB).await;
        super::life_tests::until_said(&fx, "WHYBOTH").await;
        let (held, asks, ..) = read().await.unwrap();
        assert_eq!((held, asks), (None, None));
        fx.front.end_now().await;
    })
}

/// A digest that did not go out is made again: its changes count as seen only when it is marked.
#[test]
fn a_digest_that_is_not_marked_says_the_same_again() {
    saman::block_on_current(async move {
        let fx = super::attach_tests::Fx::open_with_graph("").await;
        let host: std::sync::Arc<dyn stjorn::host::Host> = fx.front.clone();
        let digest = |mark| stjorn::manager::digest_seen(&*host, "m1", mark);
        // the first look of a manager starts from now
        assert_eq!(digest(true).await, "");
        fx.front
            .writer
            .write(&crate::runner::user(), "coord/card-create", |tx| {
                norn::write::cards::card_create(
                    tx,
                    norn::write::cards::NewCard {
                        job: None,
                        task: None,
                        kind: Some("agent".into()),
                        title: Some("t".into()),
                        data: None,
                    },
                    1.0,
                )
            })
            .await
            .unwrap();
        let first = digest(false).await;
        assert!(first.contains(": agent (open)"), "{first}");
        assert_eq!(digest(true).await, first);
        assert_eq!(digest(false).await, "");
        fx.front.end_now().await;
    })
}

/// An agent that works in a folder below the top of a linked worktree: the history's paths start at the top, the step
/// snapshot's at the folder, and each is judged as the one file it names, in the worktree and in the main checkout.
#[test]
fn a_give_of_a_session_below_the_top_asks_the_files_that_the_diffs_name() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let at = eitri::fs::canonicalize_async(d.path()).await.unwrap();
        let (main, wt) = (at.join("main"), at.join("wt"));
        let denied = serde_json::json!({"version": 1, "entries": [
            {"kind": "file", "path": wt.join("sub/in.md")},
            {"kind": "file", "path": wt.join("above.md")},
            {"kind": "file", "path": main.join("sub/in-main.md")}]})
        .to_string();
        let (dir, repo) = (at.clone(), main.clone());
        let f = crate::clock::blocking(move |b| {
            for part in ["hub", "config", "main"] {
                eitri::fs::create_dir_all(b, dir.join(part)).unwrap();
            }
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["commit", "-q", "--allow-empty", "-m", "init"],
                &["worktree", "add", "-q", "-b", "wt", "../wt"],
            ] {
                let out = crate::proc::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_SYSTEM", "/dev/null")
                    .output(b)
                    .unwrap();
                assert!(out.status.success(), "git {args:?}");
            }
            eitri::fs::create_dir_all(b, dir.join("wt/sub")).unwrap();
            let list = dir.join("config/personal-notes-deny.json");
            eitri::replace_file(b, &list, denied.as_bytes()).unwrap();
            crate::runner::effects::tests::graph_front_in(b, &dir)
        })
        .await
        .unwrap();
        f.start_owners();
        let part = |file: &str, says: &str| {
            format!("diff --git a/{file} b/{file}\n@@ -1 +1 @@\n+{says}\n")
        };
        let history = [
            part("sub/in.md", "HIDDEN1"),
            part("above.md", "HIDDEN2"),
            part("sub/in-main.md", "HIDDEN3"),
            part("sub/open.md", "SHOWN1"),
        ]
        .concat();
        let tracked = ["sub/in.md", "above.md", "sub/in-main.md", "sub/open.md"].map(String::from);
        // the same files as the snapshot of the folder names them, with one that the history does not track
        let snapshot = [
            part("in.md", "HIDDEN4"),
            part("in-main.md", "HIDDEN5"),
            part("open.md", "TWICE"),
            part("new.md", "SHOWN2"),
        ]
        .concat();
        let q = einherjar::wheel::give_allowed(
            Some(&f),
            &wt.join("sub"),
            &history,
            &tracked,
            &snapshot,
        )
        .await;
        for shown in ["SHOWN1", "SHOWN2", einherjar::wheel::KEPT] {
            assert!(q.text.contains(shown), "{shown}: {}", q.text);
        }
        for hidden in ["HIDDEN", "TWICE", "above.md", "in.md", "in-main.md"] {
            assert!(!q.text.contains(hidden), "{hidden}: {}", q.text);
        }
        // the snapshot's share alone, with no history
        let q = einherjar::wheel::give_allowed(Some(&f), &wt.join("sub"), "", &[], &snapshot).await;
        assert!(
            q.text.contains("SHOWN2") && q.text.contains("TWICE"),
            "{}",
            q.text
        );
        assert!(!q.text.contains("HIDDEN"), "{}", q.text);
        f.end_now().await;
    })
}
