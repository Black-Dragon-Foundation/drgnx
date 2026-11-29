//! Run records: merge-gate checks and finished recordings as `run` entities in `work.db`.

use super::*;
use mimir::{BoxFuture, ToolResult};
use norn::deny::DenyList;
use norn::project::ProjectRef;
use norn::tools::{Coord, GraphStore, Hub, Identity, SessionRow};
use runstav::methods::runners::{CheckRole, Verdict};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, ReadPool, TxMeta};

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
    async fn new() -> W {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        let db = CoordDb::spawn(&file);
        // the writer makes the file at its first request
        db.write(TxMeta::new("hub", Class::System, "test"), |_| Ok(()))
            .await
            .unwrap();
        let graph = GraphStore {
            writer: db.graph_writer().unwrap().clone(),
            pool: ReadPool::open(&file, 2),
            deny: Arc::new(RwLock::new(Arc::new(DenyList::load(
                &dir.path().join("home"),
                &dir.path().join("config"),
            )))),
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
                        project: None,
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
    fn place(&self, slug: &str) -> PathBuf {
        let root = self.dir.path().join(slug);
        std::fs::create_dir_all(&root).unwrap();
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
        let list = norn::tools::tools();
        let tool = list.iter().find(|t| t.name() == name).unwrap();
        match tool.call(&(self.coord.clone(), who.clone()), args).await {
            ToolResult::Ok { text, structured }
            | ToolResult::Rich {
                text, structured, ..
            } => (false, text, structured.unwrap_or(Value::Null)),
            ToolResult::Err(text) => (true, text, Value::Null),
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
    saman::block_on_current(async {
        let w = W::new().await;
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
    saman::block_on_current(async {
        let w = W::new().await;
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
}

// [D] a temp work.db (RF3, through norn's guard)
#[test]
fn an_agent_cannot_write_a_run() {
    saman::block_on_current(async {
        let w = W::new().await;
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
                            project: None,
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
}

// [D] a temp work.db
#[test]
fn a_run_links_to_its_commit_and_task() {
    saman::block_on_current(async {
        let w = W::new().await;
        // the plan whose ledger names the worktree (the importer's `data.git`)
        w.db.write(TxMeta::new("hub", Class::System, "test"), |tx| {
            entity::create(
                tx,
                EntityNew {
                    id: "plan:/org/p.md".into(),
                    kind: "plan".into(),
                    project: None,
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
    saman::block_on_current(async {
        let w = W::new().await;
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
        assert_eq!(r.meta["provenance"], "live");
        assert_eq!(r.meta["providers"], json!(["anthropic"]));
        let id = record_run(&w.db, &r).await.unwrap();
        let d = w.data(&id).await;
        assert_eq!(d["replay"], r.replay.clone().unwrap());
        assert_eq!(d["cost_usd"], 1.25);
        // the same recording again: nothing
        let txs = w.count("select count(*) from tx").await;
        assert_eq!(record_run(&w.db, &r).await.unwrap(), id);
        assert_eq!(w.count("select count(*) from tx").await, txs);
    })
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
    saman::block_on_current(async {
        let w = W::new().await;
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
}

// [D] a temp work.db, through the tools
#[test]
fn task_read_find_kind_run_finds_a_gate_check_and_a_recording() {
    saman::block_on_current(async {
        let w = W::new().await;
        let home = w.place("pa");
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
}

// [D] a temp work.db, through the tools
#[test]
fn graph_read_neighbors_of_a_commit_include_its_runs() {
    saman::block_on_current(async {
        let w = W::new().await;
        let home = w.place("pa");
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
}

// [D] a temp work.db; the order is forced: both deliveries look before either writes
#[test]
fn two_deliveries_of_one_check_end_make_one_run_and_no_error() {
    saman::block_on_current(async {
        let w = W::new().await;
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
}

// [D] a temp work.db
#[test]
fn compaction_drops_old_stages_and_keeps_the_run() {
    saman::block_on_current(async {
        let w = W::new().await;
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
}
