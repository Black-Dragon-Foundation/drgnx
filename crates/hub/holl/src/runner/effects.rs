//! `plans/*`, `reports/get`, `decisions/effects`: in `stjorn::runner::effects`; its tests that build a hub front stay
//! here.

pub use stjorn::runner::effects::*;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::coord::Writer;
    use crate::front::Front;
    use norn::store::{CoordDb, CoordError, WTx};
    use norn::write::decisions::{Decide, decide};
    use runstav::methods::plans::{ReportSubmit, TaskWrite, WriteParams};
    use runstav::types::Bounded;
    use serde_json::{Value, json};
    use std::path::Path;
    use urdr::graph::entity::Home;
    use urdr::graph::entity::{self, Changes, EntityNew, Origin};
    use urdr::graph::link;
    use urdr::graph::schema::SENTINEL;

    fn sh(b: &saman::Blocking, dir: &Path, args: &[&str]) {
        let ok = crate::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .status(b)
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo(b: &saman::Blocking) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        sh(b, d.path(), &["init", "-q", "-b", "main"]);
        d
    }

    fn commit(b: &saman::Blocking, dir: &Path, file: &str, text: &str, msg: &str) -> String {
        eitri::fs::write(b, dir.join(file), text).unwrap();
        sh(b, dir, &["add", "."]);
        sh(b, dir, &["commit", "-q", "-m", msg]);
        git(b, dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned()
    }

    fn lines(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn effects_finds_overlapping_later_hunks() {
        saman::entry(|b| {
            let d = repo(b);
            let c1 = commit(b, d.path(), "a.txt", &lines(10), "base");
            let c2 = commit(
                b,
                d.path(),
                "a.txt",
                &lines(10).replace("line 3", "THREE"),
                "decision",
            );
            let c3 = commit(
                b,
                d.path(),
                "a.txt",
                &lines(10)
                    .replace("line 3", "THREE")
                    .replace("line 9", "NINE"),
                "far away",
            );
            let c4 = commit(
                b,
                d.path(),
                "a.txt",
                &lines(10)
                    .replace("line 3", "again")
                    .replace("line 9", "NINE"),
                "same lines",
            );
            let found = later_hunks(b, d.path(), std::slice::from_ref(&c2));
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].commit, c4);
            assert_eq!(found[0].path, "a.txt");
            assert_eq!(found[0].lines, (3, 3));
            assert!(!found.iter().any(|h| h.commit == c3 || h.commit == c1));
        })
        .unwrap();
    }

    /// The coordination store `work.db` in DIR, opened in one blocking hop.
    async fn coord(dir: &Path) -> CoordDb {
        crate::runner::graph_plan_tests::coord(dir.join("work.db")).await
    }

    /// A repository with `a.txt` at "x" (the branch `job/j` there) and one commit after it, made in one blocking hop.
    async fn repo_past_job() -> tempfile::TempDir {
        crate::clock::blocking(|b| {
            let d = repo(b);
            commit(b, d.path(), "a.txt", "x\n", "base");
            sh(b, d.path(), &["branch", "job/j"]);
            commit(b, d.path(), "a.txt", "y\n", "first");
            d
        })
        .await
        .unwrap()
    }

    fn meta() -> urdr::graph::TxMeta {
        urdr::graph::TxMeta::new("t", urdr::graph::Class::System, "test")
    }

    #[test]
    fn commit_links_to_the_turns_decision() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let (d, first, commits) = crate::clock::blocking(|b| {
            let d = repo(b);
            commit(b, d.path(), "a.txt", "x\n", "base");
            sh(b, d.path(), &["branch", "job/j"]);
            let first = commit(b, d.path(), "a.txt", "y\n", "first");
            let commits = commits_since(b, d.path(), "job/j");
            (d, first, commits)
        })
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = coord(dir.path()).await;
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].0, first);
        let (repo_dir, c2) = (d.path().to_path_buf(), commits.clone());
        let (made, again, linked) = db
            .write(meta(), move |tx| {
                // a decision this session recorded, one another session recorded
                for (author, session) in [("a1", "s1"), ("a2", "s2")] {
                    let r = decide(
                        tx,
                        Decide {
                            kind: "build".into(),
                            subject: format!("by {author}"),
                            author: author.into(),
                            ..Decide::default()
                        },
                        10.0,
                    )?;
                    let norn::write::decisions::DecideResult::Ok { n, .. } = r else {
                        panic!("{r:?}")
                    };
                    let e = entity::by_id(tx.sql(), &format!("decision:{n}"))?.unwrap();
                    entity::update(
                        tx,
                        e.n,
                        None,
                        Changes {
                            data_patch: Some(json!({"session": session})),
                            ..Changes::default()
                        },
                    )?;
                }
                let made = saman::entry(|b| link_commits_in(b, tx, "s1", &repo_dir, &c2))
                    .expect("a writer thread takes a token")?;
                let again = saman::entry(|b| link_commits_in(b, tx, "s1", &repo_dir, &c2))
                    .expect("a writer thread takes a token")?;
                let mut st = tx.sql().prepare(
                    "select d.title from link l join entity d on d.n = l.dst join entity c on c.n = l.src \
                     where l.kind = 'implements' and c.kind = 'commit' and l.tx_to = ?1",
                )?;
                let linked: Vec<String> = st
                    .query_map([SENTINEL], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                Ok((made, again, linked))
            })
            .await
            .unwrap();
        assert_eq!(made, vec![format!("commit:{first}")]);
        assert!(again.is_empty());
        assert_eq!(linked, vec!["by a1".to_owned()]);
})
    }

    #[test]
    fn new_commits_are_not_read_in_a_touched_tree() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let d = repo_past_job().await;
            let dir = tempfile::tempdir().unwrap();
            let w = Writer {
                db: coord(dir.path()).await,
                signals: Default::default(),
            };
            let commits = || {
                w.db.read(|c| {
                    Ok(c.query_row(
                        "select count(*) from entity where kind = 'commit'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
            };
            // a decision of the session, so a linked commit has something to implement
            w.db.write(meta(), |tx| {
                decide(
                    tx,
                    Decide {
                        kind: "build".into(),
                        subject: "s".into(),
                        author: "a".into(),
                        ..Decide::default()
                    },
                    1.0,
                )?;
                Ok(())
            })
            .await
            .unwrap();
            link_new_commits(&w, "s1", Some("task:j#1"), d.path(), false).await;
            assert_eq!(
                commits().await.unwrap(),
                0,
                "plain git ran in a touched tree"
            );
            link_new_commits(&w, "s1", Some("task:j#1"), d.path(), true).await;
            assert_eq!(commits().await.unwrap(), 1);
        })
    }

    // a task that exists is a step: its id and notes stay, no second task is made, and the plan's mutations are its own
    #[test]
    fn a_plan_takes_a_task_that_exists_as_a_step() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            let p = |v: serde_json::Value| -> WriteParams { serde_json::from_value(v).unwrap() };
            let (first, id, count, task, said) = db
                .write(meta(), move |tx| {
                    let first = write_plan(
                        tx,
                        &p(json!({"title": "A", "tasks": [{"number": "1", "title": "made by hand"}]})),
                        &Scope::Anyone,
                    )?;
                    let id = first.tasks[0].id.clone();
                    let second = write_plan(tx, &p(json!({"title": "B", "tasks": []})), &Scope::Anyone)?;
                    let take = |number: &str, id: &str| {
                        p(json!({"plan": second.plan, "tasks": [{"number": number, "id": id}]}))
                    };
                    // a step of another plan, a task that is not there, a closed task
                    let mut said = Vec::new();
                    said.push(write_plan(tx, &take("1", &id), &Scope::Anyone).err());
                    said.push(write_plan(tx, &take("1", "task:none"), &Scope::Anyone).err());
                    let free = write_plan(
                        tx,
                        &p(json!({"title": "C", "tasks": [{"number": "1", "title": "x", "status": "dropped"}]})),
                        &Scope::Anyone,
                    )?;
                    said.push(write_plan(tx, &take("2", &free.tasks[0].id), &Scope::Anyone).err());
                    // the plan that has it takes it again: nothing new
                    let again = p(json!({"plan": first.plan, "tasks": [{"number": "1", "id": id}],
                        "mutations": [{"m": "m1", "task": "1", "mutation": "x", "row": "a::b"}]}));
                    let again = write_plan(tx, &again, &Scope::Anyone)?;
                    let count: i64 = tx.sql().query_row(
                        "select count(*) from entity where kind = 'task' and retired_tx is null",
                        [],
                        |r| r.get(0),
                    )?;
                    let task = again.tasks[0].id.clone();
                    let said: Vec<String> =
                        said.into_iter().map(|e| e.map(|e| e.to_string()).unwrap_or_default()).collect();
                    Ok((first.plan, id, count, task, said))
                })
                .await
                .unwrap();
            assert_eq!(task, id, "{first}");
            assert_eq!(count, 2, "no second task is made");
            assert!(said[0].contains("another plan"), "{said:?}");
            assert!(said[1].contains("no task"), "{said:?}");
            assert!(said[2].contains("closed") || said[2].contains("another plan"), "{said:?}");
        });
    }

    fn write_task(number: &str, blocks: &[&str]) -> TaskWrite {
        serde_json::from_value(json!({"number": number, "title": format!("task {number}"),
            "blocks": blocks}))
        .unwrap()
    }

    #[test]
    fn a_plan_round_trips_and_reports_feed_its_interfaces() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            let p = WriteParams {
                plan: None,
                project: None,
                title: Some(serde_json::from_value(json!("P")).unwrap()),
                tasks: Bounded(vec![write_task("1", &[]), write_task("2", &["1"])]),
                base_version: None,
                path: None,
                spec: None,
                mutations: None,
            };
            let p2 = p.clone();
            let (w, deps, ri, status, stale) = db
                .write(meta(), move |tx| {
                    let w = write_plan(tx, &p2, &Scope::Anyone)?;
                    let deps = load(tx.sql(), &w.plan)?.view.tasks[1].deps.clone();
                    // task 1 reports its interfaces; plan_read shows them beside task 1
                    let r: ReportSubmit =
                        serde_json::from_value(json!({"tip": "abc", "interfaces": "fn x()"}))
                            .unwrap();
                    norn::write::reports::file(tx, &w.tasks[0].id, "a1", Some("s1"), &r, 5.0)?;
                    let view = load(tx.sql(), &w.plan)?.view;
                    let stale = WriteParams {
                        plan: Some(serde_json::from_value(json!(w.plan)).unwrap()),
                        tasks: Bounded(vec![write_task("1", &[])]),
                        base_version: Some(0),
                        ..p2.clone()
                    };
                    let stale = write_plan(tx, &stale, &Scope::Anyone).is_err();
                    Ok((
                        w.clone(),
                        deps,
                        view.tasks[0].report_interfaces.clone(),
                        view.tasks[0].status.clone(),
                        stale,
                    ))
                })
                .await
                .unwrap();
            assert_eq!(w.tasks.len(), 2);
            assert_eq!(deps, vec!["1".to_owned()]);
            assert_eq!(ri.as_deref(), Some("fn x()"));
            assert_eq!(status, "in-review");
            assert!(stale);
        })
    }

    /// [gap 5] `plans/write` carries the plan's mutations table and each task's model tier into the records the process
    /// gates read (`data.mutations` of the plan, `data.model_tier` of the task); a tier that is no tier is refused.
    #[test]
    fn a_plan_write_carries_the_mutations_and_the_model_tier() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            let p: WriteParams = serde_json::from_value(json!({
                "title": "P",
                "tasks": [{"number": "3", "title": "t", "model_tier": "capable"}],
                "mutations": [{"m": "m3", "task": "Task 3", "mutation": "skip the check", "row": "a::catches_it"}],
            }))
            .unwrap();
            let bad: WriteParams = serde_json::from_value(json!({
                "title": "Q", "tasks": [{"number": "1", "title": "t", "model_tier": "huge"}],
            }))
            .unwrap();
            let (task, plan, refused) = db
                .write(meta(), move |tx| {
                    let w = write_plan(tx, &p, &Scope::Anyone)?;
                    let task = entity::by_id(tx.sql(), &w.tasks[0].id)?.unwrap().data;
                    let plan = entity::by_id(tx.sql(), &w.plan)?.unwrap().data;
                    let refused = write_plan(tx, &bad, &Scope::Anyone)
                        .err()
                        .map(|e| e.to_string());
                    Ok((task, plan, refused))
                })
                .await
                .unwrap();
            assert_eq!(task["model_tier"], "capable", "{task}");
            assert_eq!(
                plan["mutations"],
                json!([{"m": "m3", "task": "Task 3", "mutation": "skip the check", "row": "a::catches_it"}]),
                "{plan}"
            );
            assert!(
                refused.as_deref().is_some_and(|e| e.contains("model tier")),
                "{refused:?}"
            );
        })
    }

    pub(crate) fn front_in(b: &saman::Blocking, dir: &Path) -> Front {
        Front::new(
            runstav::proof::Cap::generate().unwrap(),
            dir.join("hub-x.sock"),
            crate::store::WorkDb::spawn(dir.join("work.db")).unwrap(),
            CoordDb::spawn(b, dir.join("work.db")),
        )
    }

    /// A front over the stores of the hub folder `DIR/hub`, with the graph store and the user's lists of DIR: what an
    /// import, an adopt and a mirror's move ask.
    pub(crate) fn graph_front_in(b: &saman::Blocking, dir: &Path) -> Front {
        let (hub, file) = (dir.join("hub"), dir.join("hub/work.db"));
        let db = CoordDb::spawn(b, file.clone());
        let graph = verk::GraphStore {
            writer: db.graph_writer().unwrap().clone(),
            pool: urdr::graph::ReadPool::open(&file, 2),
            deny: norn::deny::SharedDeny::load(b, &dir.join("home"), &dir.join("config")),
        };
        let tree = saman::tree::Tree::strict("test-front", saman::tree::Mode::InOrder);
        // first in the tree: the writer ends last, joined
        db.register(&tree);
        Front::with_graph(
            runstav::proof::Cap::generate().unwrap(),
            hub.join("hub-x.sock"),
            crate::store::WorkDb::spawn(file).unwrap(),
            db,
            Some(graph),
            straumr::Bus::new(straumr::Limits::default()),
            tree,
        )
    }

    /// [`front_in`] from async code: one blocking hop (the stores open).
    pub(crate) async fn front(dir: &Path) -> Front {
        let dir = dir.to_owned();
        let f = crate::clock::blocking(move |b| front_in(b, &dir))
            .await
            .unwrap();
        f.start_owners();
        f
    }

    /// A plan of TASKS (`TaskWrite`s as JSON), written as the user; its id.
    async fn written(f: &Front, tasks: Value) -> String {
        let p: WriteParams = serde_json::from_value(json!({"title": "P", "tasks": tasks})).unwrap();
        f.writer
            .write(&crate::runner::user(), "plans/write", move |tx| {
                write_plan(tx, &p, &Scope::Anyone)
            })
            .await
            .unwrap()
            .plan
    }

    /// Pure (D): a temp store.  A graph task's role, profile and body reach the job's plan.
    #[test]
    fn a_graph_task_keeps_its_role_profile_and_body() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let plan = written(
                &f,
                json!([{"number": "1", "title": "look", "role": "review", "profile": "opus",
                    "model": "claude-opus-5-5", "body": "Read the settings code."}]),
            )
            .await;
            let (_, read) = plan_for_job(&f, &plan).await.unwrap();
            let t = &read.tasks[0];
            assert_eq!(t.role, "review");
            assert_eq!(t.profile.as_deref(), Some("opus"));
            assert_eq!(t.model.as_deref(), Some("claude-opus-5-5"));
            assert_eq!(t.body, "Read the settings code.");
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  With a body and steps, the body comes first.
    #[test]
    fn a_body_comes_first_then_steps() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let plan = written(
            &f,
            json!([{"number": "1", "body": "Do it.", "steps": [{"done": false, "text": "write"}]}]),
        )
        .await;
            let (_, read) = plan_for_job(&f, &plan).await.unwrap();
            assert_eq!(read.tasks[0].body, "Do it.\n\n- [ ] write");
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  A task that names none of them reads as it always did.
    #[test]
    fn a_task_without_them_reads_as_before() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        let plan = written(
            &f,
            json!([{"number": "1", "steps": [{"done": true, "text": "write"}], "interfaces": "fn a()"}]),
        )
        .await;
        let (_, read) = plan_for_job(&f, &plan).await.unwrap();
        let t = &read.tasks[0];
        assert_eq!(t.role, "implement");
        assert_eq!((t.profile.as_deref(), t.model.as_deref()), (None, None));
        assert_eq!(t.body, "- [x] write\n\nInterfaces: fn a()");
    f.end_now().await;
})
    }

    fn project_entity(tx: &mut WTx<'_>, id: &str) -> Result<(), CoordError> {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "project".into(),
                home: Home::found(None, "a fixture"),
                title: Some(id.into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    }

    /// S4: an agent in project A neither reads, changes nor creates plans of project B.
    #[test]
    fn an_agent_reaches_its_own_projects_plans_only() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                project_entity(tx, "project:a")?;
                project_entity(tx, "project:b")?;
                let plan_in = |project: &str| WriteParams {
                    plan: None,
                    project: Some(serde_json::from_value(json!(project)).unwrap()),
                    title: Some(serde_json::from_value(json!("P")).unwrap()),
                    tasks: Bounded(vec![write_task("1", &[])]),
                    base_version: None,
                    path: None,
                    spec: None,
                    mutations: None,
                };
                let theirs = write_plan(tx, &plan_in("project:b"), &Scope::Anyone)?;
                let mine = Scope::Project {
                    id: Some("project:a".into()),
                    root: None,
                    jobs: Vec::new(),
                    sessions: Vec::new(),
                };
                // reads
                let view = load(tx.sql(), &theirs.plan)?.view;
                assert!(mine.allows_project(view.project.as_deref()).is_err());
                assert!(
                    Scope::Anyone
                        .allows_project(view.project.as_deref())
                        .is_ok()
                );
                // changes, `done` included
                let change = WriteParams {
                    plan: Some(serde_json::from_value(json!(theirs.plan)).unwrap()),
                    project: None,
                    title: None,
                    tasks: Bounded(vec![
                        serde_json::from_value(json!({"number": "1", "status": "done"})).unwrap(),
                    ]),
                    base_version: None,
                    path: None,
                    spec: None,
                    mutations: None,
                };
                assert!(write_plan(tx, &change, &mine).is_err());
                assert_eq!(
                    load(tx.sql(), &theirs.plan)?.view.tasks[0].status,
                    "open",
                    "the refused write changed nothing"
                );
                // creating one in B is refused; with no project it lands in A
                assert!(write_plan(tx, &plan_in("project:b"), &mine).is_err());
                let none = WriteParams {
                    project: None,
                    ..plan_in("project:a")
                };
                let own = write_plan(tx, &none, &mine)?;
                assert_eq!(
                    load(tx.sql(), &own.plan)?.view.project.as_deref(),
                    Some("project:a")
                );
                // an agent in no project reaches no project's plan
                let nowhere = Scope::Project {
                    id: None,
                    root: None,
                    jobs: Vec::new(),
                    sessions: Vec::new(),
                };
                assert!(write_plan(tx, &change, &nowhere).is_err());
                Ok(())
            })
            .await
            .unwrap();
        })
    }

    /// A record of no project is its job's (or its writer's): another job's task is refused.
    #[test]
    fn an_agent_reaches_its_own_jobs_tasks_only() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                let mut task = |id: &str, job: &str| {
                    entity::create(
                        tx,
                        EntityNew {
                            id: id.into(),
                            kind: "task".into(),
                            home: Home::found(None, "a fixture"),
                            title: Some(id.into()),
                            status: Some("ready".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({"job": job}),
                            origin: Origin::Recorded,
                            source: None,
                        },
                    )
                };
                let (t1, t2) = (task("task:j1-1", "j1")?, task("task:j2-1", "j2")?);
                let scope = |jobs: &[&str]| Scope::Project {
                    id: None,
                    root: None,
                    jobs: jobs.iter().map(|j| (*j).to_owned()).collect(),
                    sessions: Vec::new(),
                };
                assert!(scope(&["j1"]).allows_ent(tx.sql(), &t1).is_ok());
                assert!(scope(&["j1"]).allows_ent(tx.sql(), &t2).is_err());
                assert!(
                    scope(&["j1", "j2"]).allows_ent(tx.sql(), &t2).is_ok(),
                    "a manager reaches its workers' jobs"
                );
                assert!(scope(&[]).allows_ent(tx.sql(), &t1).is_err());
                assert!(Scope::Anyone.allows_ent(tx.sql(), &t2).is_ok());
                Ok(())
            })
            .await
            .unwrap();
        })
    }

    /// S4: a proposal is about a file; an agent reaches those under its own project's root.
    #[test]
    fn an_agent_reaches_proposals_about_its_own_projects_files_only() {
        let mine = Scope::Project {
            id: Some("project:a".into()),
            root: Some("/work/a".into()),
            jobs: Vec::new(),
            sessions: Vec::new(),
        };
        assert!(mine.allows_path(Path::new("/work/a/docs/x.md")).is_ok());
        assert!(mine.allows_path(Path::new("/work/b/docs/x.md")).is_err());
        assert!(mine.allows_path(Path::new("/work/ab/x.md")).is_err());
        let nowhere = Scope::Project {
            id: None,
            root: None,
            jobs: Vec::new(),
            sessions: Vec::new(),
        };
        assert!(nowhere.allows_path(Path::new("/work/a/x.md")).is_err());
        assert!(Scope::Anyone.allows_path(Path::new("/work/b/x.md")).is_ok());
    }

    #[test]
    fn a_fallback_report_block_is_submitted() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let msg =
                "done.\n```drgnx-report\n{\"tip\": \"abc\", \"interfaces\": \"fn y()\"}\n```\n";
            let r = fallback_block(msg).unwrap().unwrap();
            assert_eq!(r.tip.as_str(), "abc");
            assert!(fallback_block("no block").is_none());
            assert!(
                fallback_block("```drgnx-report\n{\"tip\": 1}\n```")
                    .unwrap()
                    .is_err()
            );
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            let job = norn::write::jobs::NewJob {
                id: "J".into(),
                title: "j".into(),
                plan: None,
                repo: None,
                tasks: vec![norn::write::jobs::NewTask {
                    n: 1,
                    title: "t".into(),
                    role: None,
                    deps: vec![],
                }],
                data: None,
            };
            db.write(meta(), move |tx| {
                norn::write::jobs::job_create(tx, job, 1.0)
            })
            .await
            .unwrap();
            let w = Writer {
                db: db.clone(),
                signals: Default::default(),
            };
            let id = submit_fallback(&w, "s1", Some("1"), Some("J"), msg)
                .await
                .unwrap()
                .unwrap();
            assert!(id.starts_with("report:"));
            let (iface, status) = db
                .read(move |c| {
                    let e = entity::by_id(c, &id)?.unwrap();
                    let t = entity::by_id(c, "task:J#1")?.unwrap();
                    Ok((str_of(&e, "interfaces"), t.status))
                })
                .await
                .unwrap();
            assert_eq!(iface.as_deref(), Some("fn y()"));
            assert_eq!(status.as_deref(), Some("in-review"));
            // a second block for a task in review is ignored
            assert!(
                submit_fallback(&w, "s1", Some("1"), Some("J"), msg)
                    .await
                    .is_none()
            );
        })
    }

    /// Pattern D (the parse) and B (the write is the gate): a finding from text is a note about the task, labelled.
    #[test]
    fn conclusion_block_parses_and_labels_from_text() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let msg = "ok\n```drgnx-conclusion\n{\"kind\": \"finding\", \"text\": \"x is y\", \"sources\": [{\"path\": \"a.rs\", \"lines\": [1, 4]}, {\"url\": \"https://example.test\"}]}\n```\n";
        let b = conclusion_block(msg).unwrap();
        assert_eq!((b.kind.as_str(), b.sources.len()), ("finding", 2));
        let dir = tempfile::tempdir().unwrap();
        let db = coord(dir.path()).await;
        let job = norn::write::jobs::NewJob {
            id: "J".into(),
            title: "j".into(),
            plan: None,
            repo: None,
            tasks: vec![norn::write::jobs::NewTask {
                n: 1,
                title: "t".into(),
                role: None,
                deps: vec![],
            }],
            data: None,
        };
        db.write(meta(), move |tx| {
            norn::write::jobs::job_create(tx, job, 1.0)
        })
        .await
        .unwrap();
        let w = Writer {
            db: db.clone(),
            signals: Default::default(),
        };
        let id = record_conclusion_fallback(&w, "s1", Some("1"), Some("J"), msg)
            .await
            .unwrap()
            .unwrap();
        let (origin, path, about) = db
            .read(move |c| {
                let e = entity::by_id(c, &id)?.unwrap();
                let about: i64 = c.query_row(
                    "select count(*) from link l join entity t on t.n = l.dst where l.src = ?1 and l.kind = 'about' and t.id = 'task:J#1'",
                    [e.n],
                    |r| r.get(0),
                )?;
                Ok((
                    str_of(&e, "origin"),
                    e.data.pointer("/sources/0/path").and_then(Value::as_str).map(str::to_owned),
                    about,
                ))
            })
            .await
            .unwrap();
        assert_eq!(
            (origin.as_deref(), path.as_deref(), about),
            (Some("from-text"), Some("a.rs"), 1)
        );
})
    }

    #[test]
    fn a_malformed_block_is_ignored() {
        for bad in [
            "```drgnx-conclusion\nnot json\n```",
            "```drgnx-conclusion\n{\"kind\": \"opinion\", \"text\": \"t\"}\n```",
            "```drgnx-conclusion\n{\"kind\": \"finding\", \"text\": \"  \"}\n```",
            "```drgnx-conclusion\n{\"kind\": \"finding\", \"text\": \"t\", \"sources\": [{\"nope\": 1}]}\n```",
            "no block at all",
        ] {
            assert!(conclusion_block(bad).is_none(), "{bad}");
        }
        let many: Vec<_> = (0..13).map(|i| json!({"path": format!("f{i}")})).collect();
        let over = format!(
            "```drgnx-conclusion\n{}\n```",
            json!({"kind": "finding", "text": "t", "sources": many})
        );
        assert!(conclusion_block(&over).is_none());
    }

    // ---- dependents and the store (pattern D: a temp git repo and an in-memory store, no hub) ----

    /// A repo with a decision (d1..d4 as `decision:N`) implemented by each commit, in order: c1 changes line 3, c2
    /// lines 3 and 4, c3 line 4, c4 line 9.
    async fn chain() -> (tempfile::TempDir, tempfile::TempDir, CoordDb, Vec<String>) {
        let (d, shas) = crate::clock::blocking(|b| {
            let d = repo(b);
            commit(b, d.path(), "a.txt", &lines(10), "base");
            let text = |edits: &[(&str, &str)]| {
                edits
                    .iter()
                    .fold(lines(10), |t, (from, to)| t.replace(from, to))
            };
            let c1 = commit(b, d.path(), "a.txt", &text(&[("line 3", "A3")]), "c1");
            let c2 = commit(
                b,
                d.path(),
                "a.txt",
                &text(&[("line 3", "B3"), ("line 4", "B4")]),
                "c2",
            );
            let c3 = commit(
                b,
                d.path(),
                "a.txt",
                &text(&[("line 3", "B3"), ("line 4", "C4")]),
                "c3",
            );
            let c4 = commit(
                b,
                d.path(),
                "a.txt",
                &text(&[("line 3", "B3"), ("line 4", "C4"), ("line 9", "N9")]),
                "c4",
            );
            (d, vec![c1, c2, c3, c4])
        })
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = coord(dir.path()).await;
        let (repo_dir, s2) = (d.path().to_path_buf(), shas.clone());
        db.write(meta(), move |tx| {
            for (i, sha) in s2.iter().enumerate() {
                let r = decide(
                    tx,
                    Decide {
                        kind: "build".into(),
                        subject: format!("d{}", i + 1),
                        author: "user".into(),
                        ..Decide::default()
                    },
                    1.0,
                )?;
                let norn::write::decisions::DecideResult::Ok { n, .. } = r else {
                    panic!("{r:?}")
                };
                let dec = entity::by_id(tx.sql(), &format!("decision:{n}"))?.unwrap();
                let project = tx.meta().project;
                let c = entity::create(
                    tx,
                    EntityNew {
                        id: format!("commit:{sha}"),
                        kind: "commit".into(),
                        home: Home::found(project, "a fixture"),
                        title: Some(format!("c{}", i + 1)),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"sha": sha, "repo": repo_dir.to_string_lossy()}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                link::add(tx, c.n, "implements", dec.n, None, Origin::Recorded, None)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        (d, dir, db, shas)
    }

    #[test]
    fn dependents_follows_a_chain_of_three() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let (d, _dir, db, shas) = chain().await;
            let got = dependents_in(&db, d.path(), 1).await.unwrap();
            // d1's c1 was touched again by c2 (d2), and c2's lines by c3 (d3): a chain, not one step
            assert_eq!(got.decisions, [2, 3]);
            assert_eq!(got.commits, [shas[1].clone(), shas[2].clone()]);
            assert_eq!(got.label, "computed");
        })
    }

    #[test]
    fn dependents_ignores_a_commit_on_other_lines() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let (d, _dir, db, _shas) = chain().await;
            let got = dependents_in(&db, d.path(), 1).await.unwrap();
            // d4's commit changed line 9 only
            assert!(!got.decisions.contains(&4), "{got:?}");
            let none = dependents_in(&db, d.path(), 4).await.unwrap();
            assert!(
                none.decisions.is_empty() && none.commits.is_empty(),
                "{none:?}"
            );
        })
    }

    #[test]
    fn plain_session_commits_are_linked() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let (d, base, first) = crate::clock::blocking(|b| {
            let d = repo(b);
            let base = commit(b, d.path(), "a.txt", "x\n", "base");
            let first = commit(b, d.path(), "a.txt", "y\n", "first");
            (d, base, first)
        })
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = coord(dir.path()).await;
        let repo_dir = d.path().to_path_buf();
        let b2 = base.clone();
        let found_base = db
            .write(meta(), move |tx| {
                // two steps of a chat session (no job task): the earlier one saw the tree at BASE
                for head in [Some(b2.as_str()), Some("not-a-commit"), None] {
                    let id = norn::write::steps::open(
                        tx,
                        norn::write::steps::StepNew {
                            session: "session:s1".into(),
                            task: None,
                            plan: None,
                            project: None,
                            agent: None,
                            provider: None,
                            class: norn::write::steps::StepClass::Tool,
                            start: 1.0,
                            tool: None,
                            tool_kind: None,
                            message_id: None,
                            turn_id: None,
                            snapshot: None,
                            log_version: None,
                            acp: None,
                            machine: None,
                            slots: None,
                        },
                    )?;
                    if let Some(h) = head {
                        norn::write::steps::set_head(tx, id, h)?;
                    }
                }
                let r = decide(
                    tx,
                    Decide {
                        kind: "build".into(),
                        subject: "chat decision".into(),
                        author: "user".into(),
                        ..Decide::default()
                    },
                    1.0,
                )?;
                let norn::write::decisions::DecideResult::Ok { n, .. } = r else {
                    panic!("{r:?}")
                };
                let e = entity::by_id(tx.sql(), &format!("decision:{n}"))?.unwrap();
                entity::update(
                    tx,
                    e.n,
                    None,
                    Changes {
                        data_patch: Some(json!({"session": "s1"})),
                        ..Changes::default()
                    },
                )?;
                session_base(tx.sql(), "s1")
            })
            .await
            .unwrap();
        // git runs outside the store's closure
        let (at, since) = (
            repo_dir.clone(),
            found_base.clone().unwrap_or_else(|| "HEAD".into()),
        );
        let commits = crate::clock::blocking(move |b| commits_since(b, &at, &since))
            .await
            .unwrap();
        let linked = db
            .write(meta(), move |tx| {
                saman::entry(|b| link_commits_in(b, tx, "s1", &repo_dir, &commits))
                    .expect("a writer thread takes a token")?;
                let mut st = tx.sql().prepare(
                    "select d.title from link l join entity d on d.n = l.dst join entity c on c.n = l.src \
                     where l.kind = 'implements' and c.kind = 'commit' and l.tx_to = ?1",
                )?;
                let linked: Vec<String> = st
                    .query_map([SENTINEL], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                Ok(linked)
            })
            .await
            .unwrap();
        assert_eq!(found_base.as_deref(), Some(base.as_str()));
        assert_eq!(linked, vec!["chat decision".to_owned()]);
        let _only_when_used_elsewhere = &first;
})
    }

    #[test]
    fn effects_survive_a_removed_tree() {
        saman::entry(|b| {
        let store = repo(b);
        commit(b, store.path(), "a.txt", &lines(10), "base");
        let c1 = commit(b,
            store.path(),
            "a.txt",
            &lines(10).replace("line 3", "x"),
            "d",
        );
        let c2 = commit(b,
            store.path(),
            "a.txt",
            &lines(10).replace("line 3", "y"),
            "later",
        );
        // the task's tree is gone; the run's store has the commits
        let gone = store.path().join("no-such-tree");
        let data = json!({"sha": c1, "repo": gone.to_string_lossy(), "store": store.path().to_string_lossy()});
        let found = store_in(b, &data, &|_| false).expect("the store is used");
        assert_eq!(found, store.path());
        let hunks = later_hunks(b, &found, std::slice::from_ref(&c1));
        assert_eq!(hunks.len(), 1, "{hunks:?}");
        assert_eq!(hunks[0].commit, c2);
        // the tree itself is used only while it is there and untouched
        let live = json!({"repo": store.path().to_string_lossy()});
        assert_eq!(store_in(b, &live, &|_| false).as_deref(), Some(store.path()));
        assert_eq!(store_in(b, &live, &|_| true), None);
        assert_eq!(
            store_in(b, &json!({"repo": gone.to_string_lossy()}), &|_| false),
            None
        );
    }).unwrap();
    }

    /// A plan `P` of tasks `1` and `2`, written; its id and its tasks' ids.
    fn two_tasks(tx: &mut WTx<'_>) -> Result<(String, Vec<String>), CoordError> {
        let p: WriteParams = serde_json::from_value(json!({"title": "P", "tasks": [
            {"number": "1", "title": "a"}, {"number": "2", "title": "b"}]}))
        .unwrap();
        let w = write_plan(tx, &p, &Scope::Anyone)?;
        let ids = w.tasks.iter().map(|t| t.id.clone()).collect();
        Ok((serde_json::from_value(json!(w.plan)).unwrap(), ids))
    }

    /// The task ID made the record of an adopted plan's task: its text BODY and the number its data keeps.
    fn as_record(tx: &mut WTx<'_>, id: &str, number: &str, body: &str) -> Result<(), CoordError> {
        let e = entity::by_id(tx.sql(), id)?.unwrap();
        norn::recorded::set_body(tx, e.n, body.to_owned())?;
        norn::recorded::mark(
            tx,
            e.n,
            json!({"number": number, "records": {"file": "/w/p.md", "mirror": true}}),
        )?;
        Ok(())
    }

    fn change(plan: &str, task: Value) -> WriteParams {
        serde_json::from_value(json!({"plan": plan, "tasks": [task]})).unwrap()
    }

    #[test]
    fn a_number_two_tasks_have_is_refused_with_both_ids() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                let (plan, ids) = two_tasks(tx)?;
                let second = entity::by_id(tx.sql(), &ids[1])?.unwrap().n;
                norn::recorded::mark(tx, second, json!({"number": "1"}))?;
                let set = change(&plan, json!({"number": "1", "status": "done"}));
                let refused = write_plan(tx, &set, &Scope::Anyone)
                    .map(|_| ())
                    .unwrap_err()
                    .to_string();
                assert!(
                    refused.contains(&ids[0]) && refused.contains(&ids[1]),
                    "{refused}"
                );
                Ok(())
            })
            .await
            .unwrap();
        })
    }

    /// A record made when `Task 0.1` was read as `0` keeps that number in its data: its heading says which it is.
    #[test]
    fn a_record_read_as_0_before_answers_to_0_1_and_no_task_is_made() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                let (plan, ids) = two_tasks(tx)?;
                as_record(tx, &ids[0], "0", "### Task 0.1: a\n")?;
                as_record(tx, &ids[1], "0", "### Task 0.2: b\n")?;
                let set = change(&plan, json!({"number": "0.2", "status": "accepted"}));
                let written = write_plan(tx, &set, &Scope::Anyone)?;
                assert_eq!(written.tasks[0].id, ids[1]);
                let v = load(tx.sql(), &plan)?.view;
                let numbers: Vec<&str> = v.tasks.iter().map(|t| t.number.as_str()).collect();
                assert_eq!(numbers, ["0.1", "0.2"]);
                Ok(())
            })
            .await
            .unwrap();
        })
    }

    #[test]
    fn a_replaced_status_reason_is_kept_as_a_note() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                let (plan, ids) = two_tasks(tx)?;
                let body = "### Task 1: a\n\n**Status:** open — waits for the key\nand the vault\n\n- [ ] x\n";
                as_record(tx, &ids[0], "1", body)?;
                let set = change(&plan, json!({"number": "1", "status": "accepted", "reason": "built"}));
                write_plan(tx, &set, &Scope::Anyone)?;
                let note: String = tx.sql().query_row(
                    "select coalesce(group_concat(body, ' '), '') from entity where kind = 'note' and retired_tx is null",
                    [],
                    |r| r.get(0),
                )?;
                assert!(note.contains("waits for the key and the vault"), "{note:?}");
                Ok(())
            })
            .await
            .unwrap();
        })
    }

    /// A plan task's status is one of the tracker's; `superseded` needs a `supersedes` link ending at it.
    #[test]
    fn a_plan_tasks_status_is_the_trackers_and_superseded_needs_its_link() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let db = coord(dir.path()).await;
            db.write(meta(), move |tx| {
                let first = WriteParams {
                    plan: None,
                    project: None,
                    title: Some(serde_json::from_value(json!("P")).unwrap()),
                    tasks: Bounded(vec![write_task("1", &[]), write_task("2", &[])]),
                    base_version: None,
                    path: None,
                    spec: None,
                    mutations: None,
                };
                let w = write_plan(tx, &first, &Scope::Anyone)?;
                let set = |number: &str, status: &str| WriteParams {
                    plan: Some(serde_json::from_value(json!(w.plan)).unwrap()),
                    project: None,
                    title: None,
                    tasks: Bounded(vec![
                        serde_json::from_value(json!({"number": number, "status": status}))
                            .unwrap(),
                    ]),
                    base_version: None,
                    path: None,
                    spec: None,
                    mutations: None,
                };
                let refused = write_plan(tx, &set("1", "wibble"), &Scope::Anyone).unwrap_err();
                assert!(
                    refused.to_string().contains("not a task status"),
                    "{refused}"
                );
                let refused = write_plan(tx, &set("1", "superseded"), &Scope::Anyone).unwrap_err();
                assert!(
                    refused.to_string().contains("link that task first"),
                    "{refused}"
                );
                let (old, new) = (&w.tasks[0].id, &w.tasks[1].id);
                let (o, n) = (
                    entity::by_id(tx.sql(), old)?.unwrap().n,
                    entity::by_id(tx.sql(), new)?.unwrap().n,
                );
                link::add(tx, n, "supersedes", o, None, Origin::Recorded, None)?;
                write_plan(tx, &set("1", "superseded"), &Scope::Anyone)?;
                write_plan(tx, &set("2", "accepted"), &Scope::Anyone)?;
                let v = load(tx.sql(), &w.plan)?.view;
                assert_eq!(
                    (v.tasks[0].status.as_str(), v.tasks[1].status.as_str()),
                    ("superseded", "accepted")
                );
                Ok(())
            })
            .await
            .unwrap();
        })
    }
}
