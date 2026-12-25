//! Run records: merge-gate checks and finished recordings as `run` entities in `work.db`.

use super::*;
use crate::records::process_gates;
use mimir::{BoxFuture, ToolResult};
use norn::deny::{DenyList, SharedDeny};
use norn::identity::Identity;
use norn::project::ProjectRef;
use runstav::methods::runners::{CheckRole, TestRow, TestVerdict, Verdict};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Changes, EntityNew, Origin};
use urdr::graph::passed;
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, ReadPool, TxMeta};
use verk::{Coord, GraphStore, Hub, SessionRow};

struct QuietHub;

impl Hub for QuietHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
}

struct W {
    dir: tempfile::TempDir,
    db: CoordDb,
    coord: Arc<Coord>,
}

impl W {
    async fn new(b2: &saman::Blocking) -> W {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        let at = file.clone();
        let db = crate::clock::blocking(move |b| CoordDb::spawn(b, at))
            .await
            .unwrap();
        // the writer makes the file at its first request
        db.write(TxMeta::new("hub", Class::System, "test"), |_| Ok(()))
            .await
            .unwrap();
        let graph = GraphStore {
            writer: db.graph_writer().unwrap().clone(),
            pool: ReadPool::open(&file, 2),
            deny: SharedDeny::new(DenyList::load(
                b2,
                &dir.path().join("home"),
                &dir.path().join("config"),
            )),
        };
        let coord = Arc::new(Coord::new(db.clone(), Arc::new(QuietHub)).with_graph(graph));
        W { dir, db, coord }
    }

    async fn count(&self, sql: &'static str) -> i64 {
        self.db
            .read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    /// The commit entity `commit:SHA`, as the runners' effects make it.
    async fn commit(&self, sha: &str) {
        let id = format!("commit:{sha}");
        self.db
            .write(TxMeta::new("hub", Class::System, "test"), move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id,
                        kind: "commit".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("a commit".into()),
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
            })
            .await
            .unwrap();
    }

    async fn data(&self, id: &str) -> Value {
        let id = id.to_owned();
        let text: String = self
            .db
            .read(move |c| {
                Ok(c.query_row("select data from entity where id = ?1", [&id], |r| r.get(0))?)
            })
            .await
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// The passed tests the run ID still keeps: their stage, name and whether it was skipped.
    async fn passed(&self, id: &str) -> Vec<(i64, String, bool)> {
        let id = id.to_owned();
        self.db
            .read(move |c| {
                let e = entity::by_id(c, &id)?.expect("the run");
                Ok(passed::of(c, e.n)?
                    .into_iter()
                    .map(|p| (p.stage, p.name, p.skipped))
                    .collect())
            })
            .await
            .unwrap()
    }

    /// The run ID as a process gate reads it.
    async fn view(&self, id: &str) -> vordr::process::RunView {
        let data = self.data(id).await;
        let key = id.to_owned();
        let kept = self
            .db
            .read(move |c| {
                let e = entity::by_id(c, &key)?.expect("the run");
                Ok(passed::of(c, e.n)?)
            })
            .await
            .unwrap();
        run_view_of(id, &data, &kept).expect("a run with rows reads back")
    }

    /// The task ID gets the status STATUS.
    async fn set_status(&self, id: &str, status: &str) {
        let (id, status) = (id.to_owned(), status.to_owned());
        self.db
            .write(TxMeta::new("hub", Class::System, "test"), move |tx| {
                let e = entity::by_id(tx.sql(), &id)?.expect("the task");
                entity::update(
                    tx,
                    e.n,
                    None,
                    Changes {
                        status: Some(Some(status)),
                        ..Changes::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn live_links(&self, kind: &'static str, src: &str, dst: &str) -> i64 {
        let (src, dst) = (src.to_owned(), dst.to_owned());
        self.db
            .read(move |c| {
                Ok(c.query_row(
                    "select count(*) from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
                     where l.kind = ?1 and s.id = ?2 and d.id = ?3 and l.tx_to = ?4",
                    (kind, &src, &dst, SENTINEL),
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// A folder that is a project of its own (the store mints its id when a tool first asks: [`W::project_id`]).
    fn place(&self, b: &saman::Blocking, slug: &str) -> PathBuf {
        let root = self.dir.path().join(slug);
        eitri::fs::create_dir_all(b, &root).unwrap();
        saman::lock(self.coord.projects()).insert(root.clone(), Some(self.pref(slug)));
        root
    }

    /// The project of the folder SLUG that [`W::place`] makes.
    fn pref(&self, slug: &str) -> ProjectRef {
        let root = self.dir.path().join(slug);
        let sha = format!("{:040x}", 0xabcd_u128 + slug.len() as u128);
        ProjectRef::fixture(root.to_str().unwrap(), slug, &[&sha])
    }

    /// The id of SLUG's project, as the entity says it (made in the store when it is new).
    async fn project_id(&self, slug: &str) -> String {
        let p = self.pref(slug);
        self.db
            .write(TxMeta::new("hub", Class::System, "test"), move |tx| {
                let n = norn::project::register(tx, &p)?;
                Ok(entity::by_n(tx.sql(), n)?.map(|e| e.id))
            })
            .await
            .unwrap()
            .unwrap()
    }

    fn agent(&self, home: &std::path::Path) -> Identity {
        Identity::Session {
            agent: "a1".into(),
            sid: "a1".into(),
            profile: None,
            job: None,
            task: None,
            home: home.to_path_buf(),
        }
    }

    async fn call(&self, who: &Identity, name: &str, args: Value) -> (bool, String, Value) {
        let list = verk::tools();
        let tool = list.iter().find(|t| t.name() == name).unwrap();
        match tool.call(&(self.coord.clone(), who.clone()), args).await {
            ToolResult::Ok { text, structured }
            | ToolResult::Rich {
                text, structured, ..
            } => (false, text, structured.unwrap_or(Value::Null)),
            ToolResult::Err(fail) => (true, fail.to_string(), Value::Null),
        }
    }
}

fn stage(name: &str, verdict: Verdict, tests: Option<(u32, u32)>) -> StageEnded {
    StageEnded {
        job: "job-9".into(),
        stage: name.into(),
        verdict,
        tests,
        machine: "local".into(),
        started: 100,
        ended: 160,
        log: Some("/hub/logs/job-9.log".into()),
        rows: vec![],
        command: None,
        filter: None,
        test_set: None,
    }
}

fn end(role: CheckRole) -> CheckEnded {
    CheckEnded {
        check: "chk-1".into(),
        project: "project:none".into(),
        tree: "tree1".into(),
        commit: Some("c0ffee".into()),
        worktree: Some("/wt/x".into()),
        tag: Some("uw-gate".into()),
        role,
        verdict: Verdict::Fail,
        stages: vec![
            stage("fmt", Verdict::Pass, None),
            stage("nextest", Verdict::Fail, Some((120, 2))),
        ],
        artifacts: vec!["art1".into()],
        refused: None,
    }
}

/// The records the closure sent while CALL ran.
fn sent(call: impl FnOnce(&dyn Fn(&CheckEnded))) -> Vec<RunRecord> {
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    let f = on_check_ended_with(move |r| saman::lock(&sink).push(r));
    call(&f);
    std::mem::take(&mut *saman::lock(&got))
}

// [D] a temp work.db
#[test]
fn a_gate_check_makes_one_run_with_its_stages() {
    saman::entry(|b| {
    saman::block_on_current(async {
        let w = W::new(b).await;
        let runs = sent(|f| f(&end(CheckRole::Gate)));
        assert_eq!(runs.len(), 1);
        let r = &runs[0];
        assert_eq!(
            (r.source, r.key.as_str(), r.title.as_str()),
            (RunSource::Check, "chk-1", "check uw-gate: fail")
        );
        assert_eq!(r.verdict.as_deref(), Some("fail"));
        assert_eq!((r.started, r.ended), (100, Some(160)));
        assert_eq!(r.stages.len(), 2);
        let id = record_run(&w.db, r).await.unwrap();
        assert!(id.starts_with("run:rec-"), "{id}");
        assert_eq!(
            w.count("select count(*) from entity where kind = 'run'")
                .await,
            1
        );
        let d = w.data(&id).await;
        assert_eq!(d["source"], "check");
        assert_eq!(d["verdict"], "fail");
        assert_eq!(d["commit"], "c0ffee");
        assert_eq!(d["artifacts"], json!(["art1"]));
        // the stages keep name, verdict, test counts and duration: not the job or its log
        assert_eq!(
            d["stages"][1],
            json!({"stage": "nextest", "verdict": "fail", "tests": [120, 2], "duration_s": 60, "machine": "local"})
        );
        assert_eq!(
            d["stages"][0],
            json!({"stage": "fmt", "verdict": "pass", "duration_s": 60, "machine": "local"})
        );
    })
}).unwrap();
}

// [D] pure (RF3)
#[test]
fn an_author_check_makes_no_run() {
    assert!(sent(|f| f(&end(CheckRole::Author))).is_empty());
    assert_eq!(sent(|f| f(&end(CheckRole::Gate))).len(), 1);
}

// [D] a temp work.db (RF3)
#[test]
fn a_repeated_check_end_adds_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let runs = sent(|f| {
                f(&end(CheckRole::Gate));
                f(&end(CheckRole::Gate));
            });
            assert_eq!(runs.len(), 2, "both deliveries reach the writer");
            let first = record_run(&w.db, &runs[0]).await.unwrap();
            let (txs, ents) = (
                w.count("select count(*) from tx").await,
                w.count("select count(*) from entity").await,
            );
            let again = record_run(&w.db, &runs[1]).await.unwrap();
            assert_eq!(first, again);
            assert_eq!(w.count("select count(*) from tx").await, txs, "no new tx");
            assert_eq!(w.count("select count(*) from entity").await, ents);
            // a changed verdict for the same check is the same run, updated
            let mut later = runs[0].clone();
            later.verdict = Some("pass".into());
            record_run(&w.db, &later).await.unwrap();
            assert_eq!(
                w.count("select count(*) from entity where kind = 'run'")
                    .await,
                1
            );
            assert_eq!(w.data(&first).await["verdict"], "pass");
        })
    })
    .unwrap();
}

// the jobs service tells an end again when it does not know that the hub took it: the end is a run when it is answered
// for, once, and an author's check is none
#[test]
fn an_end_that_is_told_again_is_one_run() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let runs = "select count(*) from entity where kind = 'run'";
            take_end(&w.db, &end(CheckRole::Author)).await.unwrap();
            assert_eq!(w.count(runs).await, 0, "an author's check");
            take_end(&w.db, &end(CheckRole::Gate)).await.unwrap();
            assert_eq!(w.count(runs).await, 1);
            let txs = w.count("select count(*) from tx").await;
            take_end(&w.db, &end(CheckRole::Gate)).await.unwrap();
            assert_eq!(w.count(runs).await, 1);
            assert_eq!(w.count("select count(*) from tx").await, txs, "no new tx");
        })
    })
    .unwrap();
}

// [D] a temp work.db (RF3, through norn's guard)
#[test]
fn an_agent_cannot_write_a_run() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            for meta in [
                TxMeta::new("agent:s1", Class::Agent, "mcp:task_write/create"),
                TxMeta::new("ext:claude:1-ab", Class::Ext, "mcp:note_add"),
                TxMeta::new("user", Class::User, "test"),
            ] {
                let class = meta.class;
                let r =
                    w.db.write(meta, |tx| {
                        entity::create(
                            tx,
                            EntityNew {
                                id: "run:forged".into(),
                                kind: "run".into(),
                                home: Home::found(None, "a fixture"),
                                title: Some("forged".into()),
                                status: Some("done".into()),
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({}),
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )?;
                        Ok(())
                    })
                    .await;
                let e = r.unwrap_err();
                assert!(
                    e.to_string().contains("runs are the hub's"),
                    "{class:?}: {e}"
                );
            }
            assert_eq!(
                w.count("select count(*) from entity where kind = 'run'")
                    .await,
                0
            );
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn a_run_links_to_its_commit_and_task() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            // the plan whose ledger names the worktree (the importer's `data.git`)
            w.db.write(TxMeta::new("hub", Class::System, "test"), |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: "plan:/org/p.md".into(),
                        kind: "plan".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("P".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"git": {"branch": "task/x", "worktree": "/wt/x"}}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
            w.commit("c0ffee").await;
            let r = sent(|f| f(&end(CheckRole::Gate))).remove(0);
            let id = record_run(&w.db, &r).await.unwrap();
            assert_eq!(w.live_links("ran_for", &id, "commit:c0ffee").await, 1);
            assert_eq!(w.live_links("ran_for", &id, "plan:/org/p.md").await, 1);
            // a check of a worktree no plan names, with no commit: no links
            let mut other = r.clone();
            other.key = "chk-2".into();
            other.worktree = Some("/wt/none".into());
            other.commit = None;
            let id2 = record_run(&w.db, &other).await.unwrap();
            assert_eq!(
                w.count("select count(*) from link where kind = 'ran_for'")
                    .await,
                2,
                "{id2} has none"
            );
        })
    })
    .unwrap();
}

fn manifest(status: &str) -> Value {
    json!({
        "format": "drgnx-recording", "version": 1, "status": status, "provenance": "live",
        "started": "2026-11-01T10:00:00Z", "ended": "2026-11-01T10:30:00Z",
        "spend": {"usd": 1.25}, "adapters": [{"name": "claude", "version": "1"}],
        "providers": ["anthropic"]
    })
}

// [D] pure
#[test]
fn a_complete_recording_is_a_run_with_its_replay() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let dir = Path::new("/org/recordings/drgnx/2026-11-01-smoke");
            let r = from_manifest(dir, &manifest("complete")).unwrap().unwrap();
            assert_eq!(
                (r.source, r.key.as_str()),
                (RunSource::Recording, "2026-11-01-smoke")
            );
            assert_eq!(r.title, "recording 2026-11-01-smoke: complete");
            assert_eq!((r.started, r.ended), (1_793_527_200, Some(1_793_529_000)));
            assert_eq!(r.cost_usd, Some(1.25));
            assert_eq!(
                r.replay.as_deref(),
                Some("DRGNX_REPLAY=/org/recordings/drgnx/2026-11-01-smoke ratatoskr serve")
            );
            let meta = r
                .meta
                .clone()
                .expect("a recording has its manifest's words");
            assert_eq!(meta.provenance.as_deref(), Some("live"));
            assert_eq!(meta.providers, Some(vec!["anthropic".to_owned()]));
            let id = record_run(&w.db, &r).await.unwrap();
            let d = w.data(&id).await;
            assert_eq!(d["replay"], r.replay.clone().unwrap());
            assert_eq!(d["cost_usd"], 1.25);
            // the same recording again: nothing
            let txs = w.count("select count(*) from tx").await;
            assert_eq!(record_run(&w.db, &r).await.unwrap(), id);
            assert_eq!(w.count("select count(*) from tx").await, txs);
        })
    })
    .unwrap();
}

// [D] pure
#[test]
fn an_incomplete_recording_makes_no_run_yet() {
    let dir = Path::new("/r/x");
    assert_eq!(from_manifest(dir, &manifest("incomplete")).unwrap(), None);
    assert!(from_manifest(dir, &manifest("complete")).unwrap().is_some());
}

// [D] pure
#[test]
fn an_unknown_manifest_format_is_skipped_and_logged() {
    let dir = Path::new("/r/x");
    let mut m = manifest("complete");
    m["format"] = json!("something-else");
    assert_eq!(
        from_manifest(dir, &m).unwrap_err().kind(),
        villa::Kind::Invalid
    );
    let mut newer = manifest("complete");
    newer["version"] = json!(99);
    assert!(from_manifest(dir, &newer).is_err());
    assert!(from_manifest(dir, &json!({})).is_err());
}

// [D] a temp work.db
#[test]
fn a_removed_recordings_run_stays_with_replay_marked_gone() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let r = from_manifest(Path::new("/r/2026-11-01-smoke"), &manifest("complete"))
                .unwrap()
                .unwrap();
            let id = record_run(&w.db, &r).await.unwrap();
            assert!(mark_gone(&w.db, "2026-11-01-smoke").await.unwrap());
            let d = w.data(&id).await;
            assert_eq!(d["replay_gone"], true);
            assert!(d.get("replay").is_none_or(Value::is_null), "{d}");
            assert_eq!(d["verdict"], "complete", "the run itself stays");
            assert_eq!(
                w.count("select count(*) from entity where kind = 'run' and retired_tx is null")
                    .await,
                1
            );
            // once is enough; a recording that never made a run has nothing to mark
            let txs = w.count("select count(*) from tx").await;
            assert!(!mark_gone(&w.db, "2026-11-01-smoke").await.unwrap());
            assert!(!mark_gone(&w.db, "never-seen").await.unwrap());
            assert_eq!(w.count("select count(*) from tx").await, txs);
            // the same manifest recorded again does not bring the replay back
            record_run(&w.db, &r).await.unwrap();
            assert_eq!(w.data(&id).await["replay_gone"], true);
        })
    })
    .unwrap();
}

// [D] a temp work.db, through the tools
#[test]
fn task_read_find_kind_run_finds_a_gate_check_and_a_recording() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let home = w.place(b, "pa");
            let a = w.agent(&home);
            // one tool call makes the project's entity
            let (err, text, _) = w.call(&a, "task_read", json!({"op": "find"})).await;
            assert!(!err, "{text}");
            let pid = w.project_id("pa").await;
            let mut gate = sent(|f| f(&end(CheckRole::Gate))).remove(0);
            gate.project = Some(pid.clone());
            let gate_id = record_run(&w.db, &gate).await.unwrap();
            let mut rec = from_manifest(Path::new("/r/2026-11-01-smoke"), &manifest("complete"))
                .unwrap()
                .unwrap();
            rec.project = Some(pid);
            let rec_id = record_run(&w.db, &rec).await.unwrap();
            let (err, text, o) = w
                .call(&a, "task_read", json!({"op": "find", "kind": "run"}))
                .await;
            assert!(!err, "{text}");
            let mut ids: Vec<&str> = o["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap())
                .collect();
            ids.sort_unstable();
            let mut want = [gate_id.as_str(), rec_id.as_str()];
            want.sort_unstable();
            assert_eq!(ids, want, "{o}");
        })
    })
    .unwrap();
}

// [D] a temp work.db, through the tools
#[test]
fn graph_read_neighbors_of_a_commit_include_its_runs() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let home = w.place(b, "pa");
            let a = w.agent(&home);
            w.call(&a, "task_read", json!({"op": "find"})).await;
            let pid = w.project_id("pa").await;
            w.commit("c0ffee").await;
            let mut gate = sent(|f| f(&end(CheckRole::Gate))).remove(0);
            gate.project = Some(pid);
            let run = record_run(&w.db, &gate).await.unwrap();
            let (err, text, o) = w
                .call(
                    &a,
                    "graph_read",
                    json!({"op": "neighbors", "id": "commit:c0ffee", "depth": 1}),
                )
                .await;
            assert!(!err, "{text}");
            assert!(
                o["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["id"] == run.as_str()),
                "{o}"
            );
        })
    })
    .unwrap();
}

// [D] a temp work.db; the order is forced: both deliveries look before either writes
#[test]
fn two_deliveries_of_one_check_end_make_one_run_and_no_error() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let r = sent(|f| f(&end(CheckRole::Gate))).remove(0);
            let first = look(&w.db, &r).await.unwrap();
            let second = look(&w.db, &r).await.unwrap();
            let x = write(&w.db, &r, first).await.unwrap();
            let y = write(&w.db, &r, second)
                .await
                .expect("the second delivery finds the run already there");
            assert_eq!(x, y);
            assert_eq!(
                w.count("select count(*) from entity where kind = 'run'")
                    .await,
                1
            );
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn compaction_drops_old_stages_and_keeps_the_run() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let now = crate::clock::wall_secs() as u64;
            w.commit("c0ffee").await;
            let mut old = sent(|f| f(&end(CheckRole::Gate))).remove(0);
            old.started = now - 100 * 86_400;
            old.ended = Some(now - 100 * 86_400 + 60);
            let mut young = old.clone();
            young.key = "chk-young".into();
            young.started = now - 2 * 86_400;
            young.ended = Some(now - 2 * 86_400 + 60);
            let old_id = record_run(&w.db, &old).await.unwrap();
            let young_id = record_run(&w.db, &young).await.unwrap();
            assert_eq!(compact_runs(&w.db, 90).await.unwrap(), 1);
            let d = w.data(&old_id).await;
            assert!(d.get("stages").is_none_or(Value::is_null), "{d}");
            assert_eq!(d["stages_dropped"], true);
            assert_eq!(d["verdict"], "fail", "the run and its verdict stay");
            assert_eq!(w.live_links("ran_for", &old_id, "commit:c0ffee").await, 1);
            assert_eq!(
                w.data(&young_id).await["stages"].as_array().unwrap().len(),
                2
            );
            // again: nothing left to drop, no tx
            let txs = w.count("select count(*) from tx").await;
            assert_eq!(compact_runs(&w.db, 90).await.unwrap(), 0);
            assert_eq!(w.count("select count(*) from tx").await, txs);
        })
    })
    .unwrap();
}

/// A gate check whose nextest stage has each test's name and verdict.
fn end_with_rows() -> CheckEnded {
    let mut e = end(CheckRole::Gate);
    e.stages[1].rows = vec![
        TestRow {
            name: "a::passes".into(),
            verdict: TestVerdict::Pass,
        },
        TestRow {
            name: "c::fails".into(),
            verdict: TestVerdict::Fail,
        },
    ];
    e.stages[1].command = Some("cargo nextest run".into());
    e
}

// [D] a temp work.db
#[test]
fn a_gate_run_records_each_tests_name_and_verdict() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let r = sent(|f| f(&end_with_rows())).remove(0);
            let id = record_run(&w.db, &r).await.unwrap();
            let d = w.data(&id).await;
            assert_eq!(
                d["stages"][1]["rows"],
                json!([{"name": "c::fails", "verdict": "fail"}]),
                "the run's data keeps the failed tests only"
            );
            assert_eq!(w.passed(&id).await, [(1, "a::passes".to_owned(), false)]);
            let view = w.view(&id).await;
            assert_eq!(view.stages[1].rows.len(), 2);
            assert_eq!(d["stages"][1]["command"], "cargo nextest run");
            // a stage with no rows keeps none
            assert!(d["stages"][0].get("rows").is_none(), "{d}");
            // the check's tag is the run's: a mutation's run is told by it
            assert_eq!(d["tag"], "uw-gate");
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn a_filtered_red_run_keeps_its_filter_and_test_set() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let mut e = end_with_rows();
            e.stages[1].filter = Some("test(fails)".into());
            e.stages[1].test_set = Some("abc123".into());
            let r = sent(|f| f(&e)).remove(0);
            let id = record_run(&w.db, &r).await.unwrap();
            let d = w.data(&id).await;
            assert_eq!(d["stages"][1]["filter"], "test(fails)");
            assert_eq!(d["stages"][1]["test_set"], "abc123");
            // and the run reads back as the record it was
            let back = w.view(&id).await;
            assert_eq!(back.stages[1].rows.len(), 2);
            assert_eq!(back.stages[1].filter.as_deref(), Some("test(fails)"));
        })
    })
    .unwrap();
}

/// A task of the worktree WT, open.
async fn open_task(w: &W, id: &str, wt: &str) {
    let (id, wt) = (id.to_owned(), wt.to_owned());
    w.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id,
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
                title: Some("a task".into()),
                status: Some("open".into()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({"worktree": wt}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

const TWO_RED_ROWS: &str = "### Task 3: a thing\n\n**Kind:** feature\n\n- [ ] **Tests:**\n  - `a::fails_one`;\n  - `c::fails_two`.\n";

/// A feature task of the worktree WT in its build stage, whose body names two red rows.
async fn feature_task(w: &W, id: &str, wt: &str) {
    let (id, wt) = (id.to_owned(), wt.to_owned());
    w.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.clone(),
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
                title: Some("a task".into()),
                status: Some("open".into()),
                body: Some(TWO_RED_ROWS.into()),
                priority: None,
                assignee: None,
                data: json!({"worktree": wt}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        let hub = norn::lifecycle::caller_of(tx);
        norn::lifecycle::stage::start(tx, &id, norn::lifecycle::stage::WorkKind::Feature, &hub)?;
        norn::lifecycle::stage::transition(
            tx,
            &id,
            norn::lifecycle::stage::Event::GateMet(
                norn::lifecycle::stage::GateName::PlanApproved,
                "approved".into(),
            ),
            &hub,
            1.0,
        )?;
        norn::lifecycle::stage::transition(
            tx,
            &id,
            norn::lifecycle::stage::Event::Advance,
            &hub,
            2.0,
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

/// A gate check of worktree WT whose nextest stage ran the rows ROWS.
fn run_of_rows(key: &str, wt: &str, tree: &str, rows: &[(&str, TestVerdict)]) -> RunRecord {
    let mut e = end(CheckRole::Gate);
    e.check = key.into();
    e.tree = tree.into();
    e.worktree = Some(wt.into());
    e.stages[1].rows = rows
        .iter()
        .map(|(n, v)| TestRow {
            name: (*n).into(),
            verdict: *v,
        })
        .collect();
    sent(|f| f(&e)).remove(0)
}

// [D] a temp work.db
#[test]
fn review_is_refused_without_a_run_where_each_red_row_ran_and_failed() {
    saman::entry(|b| {
        use norn::lifecycle::stage::{self, GateName};
        saman::block_on_current(async {
            let w = W::new(b).await;
            feature_task(&w, "task:red", "/wt/red").await;
            let met = |w: &W| {
                let db = w.db.clone();
                async move {
                    db.read(|c| Ok(stage::gates_met(c, "task:red").unwrap()))
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|(g, _)| g)
                        .collect::<Vec<_>>()
                }
            };
            // no run: nothing is met
            assert!(
                process_gates::refresh(&w.db, "task:red")
                    .await
                    .unwrap()
                    .is_empty()
            );
            // a run where only one of the two rows failed: the red is not met
            let one = run_of_rows(
                "chk-one",
                "/wt/red",
                "tree1",
                &[
                    ("a::fails_one", TestVerdict::Fail),
                    ("c::fails_two", TestVerdict::Pass),
                ],
            );
            record_run(&w.db, &one).await.unwrap();
            assert!(
                process_gates::refresh(&w.db, "task:red")
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(!met(&w).await.contains(&GateName::Red));
            // a run of another worktree does not count for the task
            let other = run_of_rows(
                "chk-other",
                "/wt/other",
                "tree1",
                &[
                    ("a::fails_one", TestVerdict::Fail),
                    ("c::fails_two", TestVerdict::Fail),
                ],
            );
            record_run(&w.db, &other).await.unwrap();
            assert!(
                process_gates::refresh(&w.db, "task:red")
                    .await
                    .unwrap()
                    .is_empty()
            );
            // one run where each red row ran and failed: the gate is met, once
            let both = run_of_rows(
                "chk-both",
                "/wt/red",
                "tree2",
                &[
                    ("a::fails_one", TestVerdict::Fail),
                    ("c::fails_two", TestVerdict::Fail),
                ],
            );
            record_run(&w.db, &both).await.unwrap();
            assert_eq!(
                process_gates::refresh(&w.db, "task:red").await.unwrap(),
                vec![GateName::Red]
            );
            assert!(
                process_gates::refresh(&w.db, "task:red")
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(met(&w).await.contains(&GateName::Red));
            // the build still does not leave for review: no green run
            let got =
                w.db.write(TxMeta::new("hub", Class::System, "test"), |tx| {
                    let hub = norn::lifecycle::caller_of(tx);
                    Ok(stage::transition(
                        tx,
                        "task:red",
                        stage::Event::Advance,
                        &hub,
                        9.0,
                    ))
                })
                .await
                .unwrap();
            assert!(got.is_err(), "{got:?}");
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn compaction_keeps_the_rows_an_open_task_needs() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let now = crate::clock::wall_secs() as u64;
            open_task(&w, "task:needs", "/wt/needs").await;
            let mut kept = sent(|f| f(&end_with_rows())).remove(0);
            kept.key = "chk-kept".into();
            kept.worktree = Some("/wt/needs".into());
            kept.started = now - 100 * 86_400;
            kept.ended = Some(now - 100 * 86_400 + 60);
            let mut dropped = kept.clone();
            dropped.key = "chk-dropped".into();
            dropped.worktree = Some("/wt/nobody".into());
            let kept_id = record_run(&w.db, &kept).await.unwrap();
            let dropped_id = record_run(&w.db, &dropped).await.unwrap();
            assert_eq!(w.live_links("ran_for", &kept_id, "task:needs").await, 1);
            assert_eq!(compact_runs(&w.db, 90).await.unwrap(), 1);
            assert_eq!(
                w.view(&kept_id).await.stages[1].rows.len(),
                2,
                "the open task's run keeps its rows"
            );
            assert_eq!(w.data(&dropped_id).await["stages_dropped"], true);
        })
    })
    .unwrap();
}

/// A task ID of KIND, of the worktree WT, whose body is BODY, with its stage started.
async fn staged_task(
    w: &W,
    id: &str,
    wt: &str,
    body: &str,
    kind: norn::lifecycle::stage::WorkKind,
) {
    let (id, wt, body) = (id.to_owned(), wt.to_owned(), body.to_owned());
    w.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.clone(),
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
                title: Some("a task".into()),
                status: Some("open".into()),
                body: Some(body),
                priority: None,
                assignee: None,
                data: json!({"worktree": wt}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        let hub = norn::lifecycle::caller_of(tx);
        norn::lifecycle::stage::start(tx, &id, kind, &hub)?;
        Ok(())
    })
    .await
    .unwrap();
}

/// TASK after the hub's EVENTS, in one tx.
async fn hub_sends(w: &W, task: &str, events: Vec<norn::lifecycle::stage::Event>) {
    let task = task.to_owned();
    w.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        let hub = norn::lifecycle::caller_of(tx);
        for e in events {
            norn::lifecycle::stage::transition(tx, &task, e, &hub, 1.0)?;
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// A gate check of WT whose every stage passed, at COMMIT.
fn green_run(key: &str, wt: &str, tree: &str, commit: &str, rows: &[&str]) -> RunRecord {
    let rows: Vec<(&str, TestVerdict)> = rows.iter().map(|r| (*r, TestVerdict::Pass)).collect();
    let mut r = run_of_rows(key, wt, tree, &rows);
    for s in &mut r.stages {
        s.verdict = Verdict::Pass;
    }
    r.verdict = Some("pass".into());
    r.commit = Some(commit.into());
    r
}

async fn stage_now(w: &W, task: &'static str) -> norn::lifecycle::stage::Stage {
    w.db.read(move |c| Ok(norn::lifecycle::stage::read(c, task).unwrap()))
        .await
        .unwrap()
}

// [D] a temp work.db
/// [gap 1] The hub's runs move a task on from the stages only gates decide: a bugfix leaves debug at its red, and a
/// final review finishes at a green branch.
#[test]
fn the_run_gates_move_debug_and_final_review_on() {
    saman::entry(|b| {
        use norn::lifecycle::stage::{Event, GateName, Stage, WorkKind};
        saman::block_on_current(async {
            let w = W::new(b).await;
            staged_task(&w, "task:bug", "/wt/bug", TWO_RED_ROWS, WorkKind::Bugfix).await;
            assert_eq!(stage_now(&w, "task:bug").await, Stage::Debug);
            let red = run_of_rows(
                "chk-bug",
                "/wt/bug",
                "tree1",
                &[
                    ("a::fails_one", TestVerdict::Fail),
                    ("c::fails_two", TestVerdict::Fail),
                ],
            );
            record_run(&w.db, &red).await.unwrap();
            process_gates::refresh(&w.db, "task:bug").await.unwrap();
            assert_eq!(stage_now(&w, "task:bug").await, Stage::Build);
            // a feature in its final review, every finding closed
            staged_task(&w, "task:fin", "/wt/fin", "", WorkKind::Feature).await;
            let met = |g| Event::GateMet(g, "run:rec-0".into());
            hub_sends(
                &w,
                "task:fin",
                vec![
                    met(GateName::PlanApproved),
                    Event::Advance,
                    met(GateName::Red),
                    met(GateName::Green),
                    met(GateName::Mutations),
                    Event::Advance,
                    met(GateName::ReviewClean),
                    Event::Advance,
                ],
            )
            .await;
            assert_eq!(stage_now(&w, "task:fin").await, Stage::FinalReview);
            let green = green_run("chk-fin", "/wt/fin", "tree3", "c0ffee", &["a::b"]);
            record_run(&w.db, &green).await.unwrap();
            let got = process_gates::refresh(&w.db, "task:fin").await.unwrap();
            assert!(got.contains(&GateName::BranchGreen), "{got:?}");
            assert_eq!(stage_now(&w, "task:fin").await, Stage::Finish);
        })
    })
    .unwrap();
}

/// [gap 3] The review package of a task is built from its runs: the head is the newest run's commit, and the test edits
/// are the test files changed after the red run's tree, read with git in the run's worktree.
#[test]
fn the_review_package_is_built_from_the_red_tree_to_the_head() {
    saman::entry(|b| {
        use norn::lifecycle::stage::{Event, GateName, WorkKind};
        let git = |dir: &std::path::Path, args: &[&str]| -> String {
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
            assert!(out.status.success(), "{args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let repo = tempfile::tempdir().unwrap();
        let put = |file: &str, text: &str| {
            let p = repo.path().join(file);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::fs::write(b, p, text).unwrap();
            git(repo.path(), &["add", "-A"]);
            git(repo.path(), &["commit", "-q", "-m", file]);
        };
        git(repo.path(), &["init", "-q", "-b", "main"]);
        put("src/a.rs", "pub fn a() {}\n");
        put("test/a.rs", "fn t() {\n    assert_eq!(f(), 3);\n}\n");
        let red_tree = git(repo.path(), &["rev-parse", "HEAD^{tree}"]);
        put("src/a.rs", "pub fn a() { 1 }\n");
        put("test/a.rs", "fn t() {\n}\n");
        let head = git(repo.path(), &["rev-parse", "HEAD"]);
        let wt = repo.path().to_string_lossy().into_owned();
        saman::block_on_current(async {
            let w = W::new(b).await;
            // no runs yet: no package
            staged_task(&w, "task:pk", &wt, TWO_RED_ROWS, WorkKind::Feature).await;
            assert_eq!(
                process_gates::review_package(&w.db, "task:pk")
                    .await
                    .unwrap(),
                None
            );
            let red = run_of_rows(
                "chk-red",
                &wt,
                &red_tree,
                &[
                    ("a::fails_one", TestVerdict::Fail),
                    ("c::fails_two", TestVerdict::Fail),
                ],
            );
            record_run(&w.db, &red).await.unwrap();
            let green = green_run(
                "chk-green",
                &wt,
                "tree9",
                &head,
                &["a::fails_one", "c::fails_two"],
            );
            record_run(&w.db, &green).await.unwrap();
            hub_sends(
                &w,
                "task:pk",
                vec![Event::GateMet(GateName::PlanApproved, "x".into())],
            )
            .await;
            process_gates::refresh(&w.db, "task:pk").await.unwrap();
            let id = process_gates::review_package(&w.db, "task:pk")
                .await
                .unwrap()
                .expect("a package");
            let data = w.data(&id).await;
            assert_eq!(data["head"], json!(head), "{data}");
            assert_eq!(data["test_edits"][0]["path"], "test/a.rs", "{data}");
            assert_eq!(
                data["test_edits"].as_array().map(Vec::len),
                Some(1),
                "only the test file: {data}"
            );
            assert_eq!(w.live_links("package_of", &id, "task:pk").await, 1);
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn the_names_of_passed_tests_go_when_the_last_open_task_of_the_run_ends() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            open_task(&w, "task:one", "/wt/two-tasks").await;
            open_task(&w, "task:two", "/wt/two-tasks").await;
            let mut r = sent(|f| f(&end_with_rows())).remove(0);
            r.worktree = Some("/wt/two-tasks".into());
            let id = record_run(&w.db, &r).await.unwrap();
            let kept = [(1, "a::passes".to_owned(), false)];
            assert_eq!(w.passed(&id).await, kept);
            w.set_status("task:one", "done").await;
            assert_eq!(w.passed(&id).await, kept, "one task is still open");
            w.set_status("task:two", "dropped").await;
            assert_eq!(w.passed(&id).await, []);
            assert_eq!(
                w.view(&id).await.stages[1].rows.len(),
                1,
                "the failed test stays"
            );
        })
    })
    .unwrap();
}

// [D] a temp work.db
#[test]
fn the_nightly_pass_drops_the_names_of_a_run_with_no_open_task() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let w = W::new(b).await;
            let now = crate::clock::wall_secs() as u64;
            let mut r = sent(|f| f(&end_with_rows())).remove(0);
            r.worktree = Some("/wt/nobody".into());
            r.started = now - 60;
            r.ended = Some(now);
            let id = record_run(&w.db, &r).await.unwrap();
            assert_eq!(w.passed(&id).await.len(), 1);
            assert_eq!(compact_runs(&w.db, 90).await.unwrap(), 0);
            assert_eq!(w.passed(&id).await, []);
        })
    })
    .unwrap();
}
