//! The flake register's feeds through a real front (work tracking §5.6): a recorded run's failures where its lane's
//! branch touched nothing (`stjorn::orch::evidence::record` → `stjorn::flakes::on_evidence`), and the rows the groups
//! gate holds as flaky (`stjorn::orch::groups::gate` → `stjorn::flakes::on_hold`); the edit hook's report; and the
//! records follower's pass; and the end of a gate's run that its reader missed.  Each test has its own hub folder and a
//! git repository; a job runs only in the last.

use crate::front::Front;
use crate::runner::effects::tests::graph_front_in;
use runstav::methods::exec::ExecDone;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stjorn::host::{EndsGap, Host as _, JobEnds};
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, TxMeta};
use vordr::evidence::Evidence;
use vordr::facts::Facts;
use vordr::pack::{Check, Pack, Rule};

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = crate::proc::Command::new("git")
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
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository with one commit on `main` and a branch `task/a` from it: its path.
fn repo(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let r = dir.join("repo");
    eitri::fs::create_dir_all(b, &r).unwrap();
    git(b, &r, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, r.join("README"), "r").unwrap();
    git(b, &r, &["add", "."]);
    git(b, &r, &["commit", "-q", "-m", "first"]);
    git(b, &r, &["branch", "task/a"]);
    eitri::fs::canonicalize(b, r).unwrap()
}

/// [`on_branch_in`] from async code: one blocking hop.
async fn on_branch(r: &Path, file: &str) -> String {
    let (r, file) = (r.to_owned(), file.to_owned());
    crate::clock::blocking(move |b| on_branch_in(b, &r, &file))
        .await
        .unwrap()
}

/// A commit on `task/a` that changes FILE: its sha (`main` stays checked out).
fn on_branch_in(b: &saman::Blocking, r: &Path, file: &str) -> String {
    git(b, r, &["switch", "-q", "task/a"]);
    let p = r.join(file);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::fs::write(b, &p, "changed").unwrap();
    git(b, r, &["add", "."]);
    git(b, r, &["commit", "-q", "-m", "a change"]);
    let sha = git(b, r, &["rev-parse", "HEAD"]);
    git(b, r, &["switch", "-q", "main"]);
    sha
}

struct World {
    _dir: tempfile::TempDir,
    _runtime: urdr::Store,
    f: Arc<Front>,
    repo: PathBuf,
}

/// [`world_in`] from async code: one blocking hop.
async fn world() -> World {
    let w = crate::clock::blocking(world_in).await.unwrap();
    w.f.start_owners();
    w
}

fn world_in(b: &saman::Blocking) -> World {
    let dir = tempfile::tempdir().unwrap();
    let hub = dir.path().join("hub");
    eitri::fs::create_dir_all(b, &hub).unwrap();
    let f = Arc::new(graph_front_in(b, dir.path()));
    let config = dir.path().join("config");
    eitri::fs::create_dir_all(b, &config).unwrap();
    let (store, runtime) = crate::runtime_db::open(b, dir.path()).unwrap();
    f.settings.open(config, runtime);
    let repo = repo(b, dir.path());
    World {
        _dir: dir,
        _runtime: store,
        f,
        repo,
    }
}

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "test")
}

impl World {
    /// A plan `plan:p` and its lane A, working on TASK in the repository's `task/a` against `main`.
    async fn lane_on(&self, task: &str) {
        let (wt, task) = (self.repo.to_string_lossy().into_owned(), task.to_owned());
        self.f
            .writer
            .db
            .write(hub(), move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: "plan:p".into(),
                        kind: "plan".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("P".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                norn::write::lanes::put(
                    tx,
                    norn::write::lanes::LanePut {
                        plan: "plan:p".into(),
                        name: "A".into(),
                        branch: Some("task/a".into()),
                        worktree: Some(wt),
                        base: Some("main".into()),
                        current: Some(task),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// The register's tests and the run each was last seen in.
    async fn flakes(&self) -> Vec<(String, String)> {
        self.f
            .writer
            .db
            .read(|c| Ok(norn::write::flakes::list(c)?))
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.test, f.last_run))
            .collect()
    }
}

/// The facts of a run on TREE with SELECTOR here (the environment's stamp is read in one blocking hop).
async fn facts(tree: &str, selector: &str) -> Facts {
    Facts {
        tree_key: tree.into(),
        env_stamp: crate::clock::blocking(leidangr::exec::env_stamp)
            .await
            .unwrap(),
        platform: leidangr::exec::local_platform(),
        selector: selector.into(),
    }
}

fn evidence(task: &str, job: &str, facts: Facts, rows: &str, at: f64) -> Evidence {
    let rows = vordr::rows::parse(rows);
    let failed = rows.iter().any(|r| r.verdict == vordr::rows::Verdict::Fail);
    Evidence {
        kind: if failed { "red" } else { "green" }.into(),
        task: task.into(),
        job: job.into(),
        facts,
        rows,
        truncated: false,
        at,
        note: None,
    }
}

/// [work tracking §5.6] A recorded run of a lane's task: its failure in a package the lane's branch did not touch is
/// a flake (named by the run); its failure in the package the branch changed is the branch's own red, no flake.
#[test]
fn a_recorded_runs_untouched_failure_opens_a_flake() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        on_branch(&w.repo, "crates/hub/hrafn/src/lib.rs").await;
        w.lane_on("task:/p#1").await;
        let e = evidence(
            "task:/p#1",
            "j1",
            facts("t1", "s").await,
            "test norn::x::y ... FAILED\ntest hrafn::w::z ... FAILED\n",
            10.0,
        );
        stjorn::orch::evidence::record(&*w.f, e).await.unwrap();
        assert_eq!(
            w.flakes().await,
            [("norn::x::y".to_owned(), "j1".to_owned())]
        );
        w.f.end_now().await;
    })
}

/// [work tracking §5.7] The edit hook's report (`records/edited`): an edit event with the tool, `touched` links from
/// the lane whose worktree holds the files, and the hook's rule note on that lane.
#[test]
fn records_edited_links_the_lane_and_notes_it() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        w.lane_on("task:/p#1").await;
        let file = w.repo.join("src/a.rs").to_string_lossy().into_owned();
        let p = serde_json::from_value(json!({"paths": [file], "tool": "script", "agent": "claude:s1",
                                              "note": "edit source with the Edit tool"}))
        .unwrap();
        let user = crate::dispatch::Caller {
            class: runstav::registry::Class::User,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let r = stjorn::records::edited(&*w.f, &user, p).await.unwrap();
        assert_eq!(r.touched, 1);
        assert!(r.noted.is_some(), "{r:?}");
        let lane = norn::write::lanes::lane_id("plan:p", "A");
        let got: (i64, i64, i64) = w
            .f
            .writer
            .db
            .read(move |c| {
                let q = |sql: &str| c.query_row(sql, [&lane], |r| r.get::<_, i64>(0));
                Ok((
                    c.query_row(
                        "select count(*) from event where kind = 'edit' and json_extract(data, '$.tool') = 'script'",
                        [],
                        |r| r.get(0),
                    )?,
                    q("select count(*) from link l join entity s on s.n = l.src join entity f on f.n = l.dst \
                       where l.kind = 'touched' and s.id = ?1 and f.id = 'file:src/a.rs'")?,
                    q("select count(*) from link l join entity n on n.n = l.src join entity e on e.n = l.dst \
                       where l.kind = 'about' and e.id = ?1 and json_extract(n.data, '$.kind') = 'rule' \
                       and n.body = 'edit source with the Edit tool'")?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(got, (1, 1, 1));
        w.f.end_now().await;
    })
}

/// [work tracking §5.0, §5.8] The follower's pass (`stjorn::records::pass`, what `follow` runs after each quiet
/// debounce) through a real front: a tool's status change of an adopted plan's task reaches the plan's view, and a
/// recorded decision is rendered under the org folder the view is in.  (Existing behaviour: proved by mutation.)
#[test]
fn the_followers_pass_renders_a_status_change_and_the_decisions() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let org = w._dir.path().join("org");
        eitri::fs::create_dir_all_async(org.join("docs/plans/drgnx"))
            .await
            .unwrap();
        let org = eitri::fs::canonicalize_async(org).await.unwrap();
        let plan = org.join("docs/plans/drgnx/w.md");
        eitri::fs::write_async(
            &plan,
            "# W\n\n### Task 1: a\n\n**Status:** review — built\n\n- [ ] x\n",
        )
        .await
        .unwrap();
        let db = &w.f.writer.db;
        let lane = w.f.core.records.lane();
        let r = stjorn::records::adopt::adopt(
            lane,
            db,
            &org,
            std::slice::from_ref(&plan),
            false,
            false,
        )
        .await
        .unwrap();
        assert_eq!(r.adopted.len(), 1, "{r:?}");
        let file = plan.to_string_lossy().into_owned();
        db.write(hub(), move |tx| {
            let n: i64 = tx
                .sql()
                .query_row(
                    "select n from entity where kind = 'task' and retired_tx is null \
                     and json_extract(data, '$.records.file') = ?1",
                    [&file],
                    |r| r.get(0),
                )
                .map_err(|e| norn::store::CoordError::Sql(e.to_string()))?;
            entity::update(
                tx,
                n,
                None,
                entity::Changes {
                    status: Some(Some("blocked".into())),
                    ..Default::default()
                },
            )?;
            let d = norn::write::decisions::Decide {
                kind: "build".into(),
                subject: "Warm targets".into(),
                reason: Some("A warm target builds fast.".into()),
                author: "ext:claude:42-abcdef".into(),
                ..Default::default()
            };
            norn::write::decisions::decide(tx, d, 1000.0)?;
            Ok(())
        })
        .await
        .unwrap();
        stjorn::records::pass(&*w.f).await;
        let text = eitri::fs::read_to_string_async(&plan).await.unwrap();
        assert!(text.contains("**Status:** blocked"), "{text}");
        let decision = org.join("docs/decisions/org/0001-warm-targets.md");
        assert!(
            eitri::fs::is_file_async(&decision).await,
            "{}",
            decision.display()
        );
        w.f.end_now().await;
    })
}

/// [work tracking §5.6] A row of the batch's groups that failed, then passed on the same tree, holds the batch and is a
/// flake in the register, named by the batch's run key.
#[test]
fn a_row_the_groups_gate_holds_as_flaky_is_a_flake() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let tip = on_branch(&w.repo, "src/a.rs").await;
        let batch = vec![vordr::batch::Ready {
            task: "task:/p#1".into(),
            tip,
            at: 1.0,
        }];
        let (r, ready) = (w.repo.clone(), batch.clone());
        let (_, _, tree) =
            crate::clock::blocking(move |b| stjorn::orch::groups::combined(b, &r, &ready))
                .await
                .unwrap()
                .unwrap();
        let group = Check {
            name: "unit".into(),
            dir: String::new(),
            run: vec!["bin/t".into(), "unit".into()],
        };
        w.f.groups().seed(&tree, vec![group.clone()]);
        let key = format!("batch:j1@{tree}");
        let f = facts(&tree, &vordr::gates::selector_of(&group)).await;
        let runs = [
            evidence(&key, "g1", f.clone(), "test norn::x::y ... FAILED\n", 20.0),
            evidence(&key, "g2", f, "test norn::x::y ... ok\n", 21.0),
        ];
        w.f.writer
            .db
            .write(hub(), move |tx| {
                for e in &runs {
                    norn::write::evidence::record(tx, e)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let rule = |id: &str| Rule {
            id: id.into(),
            kind: "enforced".into(),
            doc: String::new(),
        };
        let pack = Pack {
            name: "p".into(),
            version: 1,
            rules: vec![rule("affected-groups"), rule("flake-hold")],
            groups: vec!["bin/groups".into()],
            ..Pack::default()
        };
        let g = stjorn::orch::groups::gate(&*w.f, "j1", &w.repo, &pack, &batch)
            .await
            .unwrap();
        assert!(
            matches!(&g, stjorn::orch::groups::Gate::Hold(why, _) if why.contains("norn::x::y")),
            "{g:?}"
        );
        assert_eq!(w.flakes().await, [("norn::x::y".to_owned(), key)]);
        w.f.end_now().await;
    })
}

/// The ends as a test tells them.
struct Told(tokio::sync::mpsc::UnboundedReceiver<Result<ExecDone, EndsGap>>);

impl JobEnds for Told {
    fn next(&mut self) -> hattr::host::Boxed<'_, Result<ExecDone, EndsGap>> {
        Box::pin(async move { self.0.recv().await.unwrap_or(Err(EndsGap::Closed)) })
    }
}

/// A job ran in REPO and ended, and the runner of F owes its end: its end as the runner tells it.
async fn an_owed_end(f: &Arc<Front>, dir: &Path, repo: &Path) -> ExecDone {
    use crate::exec::{CheckKind, ExecSpec, Hooks, JobEvent, Starter, UserJob};
    f.in_process_jobs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (front, dir) = (f.clone(), dir.join("exec"));
    crate::clock::blocking(move |b| {
        let hooks = Hooks {
            systemd: false,
            ..Hooks::new(b)
        };
        front.core.exec.settling();
        front.core.exec.open(b, dir, hooks);
    })
    .await
    .unwrap();
    let mut events = f.core.exec.subscribe();
    let spec = ExecSpec {
        starter: Starter::User,
        cwd: repo.to_owned(),
        worktree: None,
        argv: vec!["false".into()],
        timebox: std::time::Duration::from_secs(60),
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        place: crate::runners::queue::Placement {
            local_only: true,
            ..Default::default()
        },
    };
    let id = f.core.exec.start(spec).await.unwrap();
    loop {
        match events.recv().await.unwrap() {
            JobEvent::Done(done) if done.id == id => return done,
            _ => {}
        }
    }
}

/// An end that the evidence reader missed is still evidence: after a gap the reader asks the runner which ends are owed.
/// Told once more, it is the same evidence and no second record.
#[test]
fn an_end_that_the_reader_missed_is_evidence_once() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let done = an_owed_end(&w.f, w._dir.path(), &w.repo).await;
        let run = || stjorn::orch::gates::Run {
            task: "task:/p#1".into(),
            key: ("t".into(), "s".into()),
            worktree: None,
        };
        let busy = async || w.f.jobs().busy_in_tree(&w.repo).await.unwrap();
        assert!(busy().await, "owed");
        let gone = stjorn::supervisor::job_gone(w.f.jobs(), &done.id).await;
        assert!(
            !gone,
            "a job that ended is not lost to the session that waits for it"
        );
        w.f.orch().keep(&done.id, run());
        let (tell, ends) = tokio::sync::mpsc::unbounded_channel();
        let host: Arc<dyn stjorn::host::Host> = w.f.clone();
        let reader = crate::clock::spawn(
            "test:evidence",
            stjorn::orch::evidence::run(host, Box::new(Told(ends))),
        );
        tell.send(Err(EndsGap::Lagged(0))).unwrap();
        crate::clock::real_timeout(std::time::Duration::from_secs(20), async {
            while busy().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the end is taken");
        // the same end again, for the same task
        w.f.orch().keep(&done.id, run());
        tell.send(Ok(done.clone())).unwrap();
        drop(tell);
        reader.await.unwrap();
        let of = (w.f.writer.db)
            .read(|c| norn::read::evidence::of_task(c, "task:/p#1"))
            .await
            .unwrap();
        let of: Vec<_> = of.iter().map(|e| (e.kind.as_str(), &e.job)).collect();
        assert_eq!(of, [("red", &done.id)]);
        w.f.end_now().await;
    })
}
