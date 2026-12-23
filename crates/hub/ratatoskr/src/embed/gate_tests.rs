//! The entity embedder through the hub's gateway (`muninn::embed`'s other rows need none): the provider is never
//! started, a denied source is never sent, and stale vectors fill in batches.

use super::*;
use crate::gateway::Gate;
use draugr::StdChild as Child;
use hrafn_embed::fingerprint::{FingerprintRecord, Identity, Pooling};
use norn::deny::DenyList;
use norn::store::CoordDb;
use runstav::methods::gateway::ProviderConfig;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::search::{Embedder, vec_stale};

struct Mock {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Mock {
    fn drop(&mut self) {
        annall::done(self.child.kill(), "embed");
        annall::done(self.child.wait(), "embed");
    }
}

impl Mock {
    /// [`Mock::start_in`] from async code: one blocking hop.
    async fn start(dir: &Path, script: &Value) -> Mock {
        let (dir, script) = (dir.to_owned(), script.clone());
        crate::clock::blocking(move |b| Mock::start_in(b, &dir, &script))
            .await
            .unwrap()
    }

    /// `ratatoskr-mock llm` with SCRIPT (the answers), logging to a file in DIR.
    fn start_in(b: &saman::Blocking, dir: &Path, script: &Value) -> Mock {
        let file = dir.join("script.json");
        eitri::fs::write(b, &file, script.to_string()).unwrap();
        let log = dir.join("mock.log");
        let mut child = crate::proc::Command::new(skuld::workspace_bin_built(
            b,
            "domr",
            "ratatoskr-mock",
            None,
        ))
        .args(["llm", "--script"])
        .arg(&file)
        .arg("--log")
        .arg(&log)
        .arg("--parent")
        .arg(std::process::id().to_string())
        .spawn(
            b,
            crate::proc::Io::Inherit,
            crate::proc::Io::Pipe,
            crate::proc::Io::Inherit,
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line
            .trim()
            .strip_prefix("MOCK-LLM-PORT ")
            .unwrap()
            .parse()
            .unwrap();
        Mock { child, port, log }
    }

    /// The texts of each request that reached `/embed`, in order.
    async fn requests(&self) -> Vec<Vec<String>> {
        let text = eitri::fs::read_to_string_async(self.log.clone())
            .await
            .unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get("request").cloned())
            .filter(|r| r["path"] == "/embed")
            .map(|r| {
                let body: Value = serde_json::from_str(r["body"].as_str().unwrap()).unwrap();
                body["inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }
}

/// A gateway listening, with the `tei` provider at PORT; and its embedder.
async fn tei(dir: &Path, port: u16) -> (Gate, ProviderEmbedder, saman::tree::Tree) {
    let gate = Gate::new(crate::runner::graph_plan_tests::coord(dir.join("gw.db")).await);
    let table: Vec<ProviderConfig> = serde_json::from_value(json!([
        {"id": "tei", "kind": "tei", "base": format!("http://127.0.0.1:{port}"), "auth": "none",
         "messages": false, "caps": ["embed"]}]))
    .unwrap();
    gate.apply(&table).unwrap();
    let tree = saman::tree::Tree::strict("test", saman::tree::Mode::InOrder);
    gate.listen(None, &tree).await.unwrap();
    let chain = [crate::settings::ChainStep {
        provider: "tei".into(),
        model: None,
    }];
    let e = gate.embedders(&chain).unwrap().remove(0);
    // the scripted mock answers vectors only (no `/info`): the embedder is given the identity a probe would make
    e.seed(Identity::new(
        FingerprintRecord {
            model_id: "scripted".into(),
            weights_sha256: String::new(),
            quant: String::new(),
            pooling: Pooling::Unknown,
            normalized: true,
            dims: 4,
            max_tokens: 512,
            doc_prefix: String::new(),
            query_template: QUERY_TEMPLATE.into(),
            embed_text_version: crate::search::EMBED_TEXT_VERSION,
        },
        "scripted",
    ));
    (gate, e, tree)
}

async fn put(db: &CoordDb, id: &str, source: Option<&str>, title: &str, data: Value) {
    let (id, source, title) = (id.to_owned(), source.map(str::to_owned), title.to_owned());
    db.write(meta(), move |tx| {
        urdr::graph::entity::create(
            tx,
            urdr::graph::entity::EntityNew {
                id,
                kind: "task".into(),
                project: None,
                title: Some(title),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data,
                origin: urdr::graph::entity::Origin::Recorded,
                source,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

async fn vectors(db: &CoordDb) -> i64 {
    db.read(|c| Ok(c.query_row("select count(*) from entity_vec", [], |r| r.get(0))?))
        .await
        .unwrap()
}

fn vecs(n: usize) -> String {
    json!(vec![[1.0, 0.0, 0.5, 0.25]; n]).to_string()
}

/// The deny-list of DIR's `home` and `config`, loaded on a blocking thread.
async fn allow_all(dir: &Path) -> Arc<DenyList> {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| {
        Arc::new(DenyList::load(b, &dir.join("home"), &dir.join("config")))
    })
    .await
    .unwrap()
}

#[test]
fn never_starts_the_provider() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        // a port that is down, held for the whole row: no other test's socket can be given it
        let down = eitri::socket::refused_port().unwrap();
        let port = down.port();
        let (gate, e, tree) = tei(dir.path(), port).await;
        let db = crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await;
        put(&db, "task:a", None, "alpha", json!({})).await;
        let out = fill(&db, &e, &allow_all(dir.path()).await).await;
        assert!(
            matches!(out, Outcome::Stopped { embedded: 0, .. }),
            "{out:?}"
        );
        assert_eq!(vectors(&db).await, 0);
        // nothing was started in its place
        assert!(
            eitri::socket::connect_tcp_async(("127.0.0.1", port))
                .await
                .is_err()
        );
        tree.stop(&saman::Cancel::new()).await;
        drop(gate);
        drop(down);
    })
}

#[test]
fn a_denied_source_is_never_sent() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        eitri::fs::create_dir_all_async(home.join("org"))
            .await
            .unwrap();
        // the canary is random bytes made here, never a real note
        let canary = runstav::proof::nonce().unwrap();
        let notes = home.join("org/notes.org");
        let mock = Mock::start(dir.path(), &json!([{"path": "/embed", "body": vecs(2)}])).await;
        let (_gate, e, tree) = tei(dir.path(), mock.port).await;
        let db = crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await;
        put(&db, "task:ok1", None, "fine one", json!({})).await;
        put(
            &db,
            "task:src",
            Some(notes.to_str().unwrap()),
            &format!("by source {canary}"),
            json!({}),
        )
        .await;
        put(
            &db,
            "task:path",
            Some("recorded"),
            &format!("by data path {canary}"),
            json!({"path": notes.to_str().unwrap()}),
        )
        .await;
        put(
            &db,
            &format!("file:{}", notes.display()),
            Some("recorded"),
            &format!("by id {canary}"),
            json!({}),
        )
        .await;
        put(
            &db,
            "task:odd",
            Some("somewhere/relative"),
            &format!("unknown form {canary}"),
            json!({}),
        )
        .await;
        put(&db, "task:ok2", Some("commit"), "fine two", json!({})).await;
        let deny = allow_all(dir.path()).await;
        let out = fill(&db, &e, &deny).await;
        assert_eq!(
            out,
            Outcome::Filled {
                embedded: 2,
                denied: 4
            }
        );
        let sent = mock.requests().await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], ["fine one", "fine two"]);
        let log = eitri::fs::read_to_string_async(&mock.log).await.unwrap();
        assert!(!log.contains(&canary), "a denied text reached the provider");
        assert_eq!(vectors(&db).await, 2);
        tree.stop(&saman::Cancel::new()).await;
    })
}

#[test]
fn fills_stale_vectors_in_batches() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        // 130 entities: batches of 64, 64 and 2, told apart by the first text of each
        let script = json!([
            {"path": "/embed", "match": "text 000", "body": vecs(64)},
            {"path": "/embed", "match": "text 064", "body": vecs(64)},
            {"path": "/embed", "match": "text 128", "body": vecs(2)},
        ]);
        let mock = Mock::start(dir.path(), &script).await;
        let (_gate, e, tree) = tei(dir.path(), mock.port).await;
        let db = crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await;
        for i in 0..130 {
            put(
                &db,
                &format!("task:e{i:03}"),
                None,
                &format!("text {i:03}"),
                json!({}),
            )
            .await;
        }
        let out = fill(&db, &e, &allow_all(dir.path()).await).await;
        assert_eq!(
            out,
            Outcome::Filled {
                embedded: 130,
                denied: 0
            }
        );
        let sizes: Vec<usize> = mock.requests().await.iter().map(Vec::len).collect();
        assert_eq!(sizes, [64, 64, 2]);
        assert_eq!(vectors(&db).await, 130);
        let model = Embedder::model(&e);
        assert_eq!(model.len(), 64, "the vectors are keyed by a fingerprint");
        let stale = db
            .read(move |c| Ok(vec_stale(c, &model, 10)?))
            .await
            .unwrap();
        assert!(stale.is_empty());
        // a second round has nothing to do and sends nothing
        assert_eq!(
            fill(&db, &e, &allow_all(dir.path()).await).await,
            Outcome::Nothing
        );
        assert_eq!(mock.requests().await.len(), 3);
        tree.stop(&saman::Cancel::new()).await;
    })
}

/// The perf row `embed-idle-dead-provider`: the hub's embedder over 10 virtual minutes with the only provider (a TEI
/// that refuses, through the gateway) down costs under its budget of one percent of one core's CPU.
#[cfg(target_os = "linux")]
#[test]
fn embed_idle_dead_provider() {
    use std::time::Duration;
    use stund::Instant;
    const MIN: Duration = Duration::from_secs(60);
    saman::block_on_current(async move {
        // the budget the Lisp era kept in test/perf/budgets.eld (gone with it)
        let pct: f64 = 1.0;
        let dir = tempfile::tempdir().unwrap();
        // a port that is down, held for the whole row: no other test's socket can be given it
        let down = eitri::socket::refused_port().unwrap();
        let port = down.port();
        let (_gate, e, tree) = tei(dir.path(), port).await;
        let db = crate::runner::graph_plan_tests::coord(dir.path().join("work.db")).await;
        for i in 0..300 {
            put(
                &db,
                &format!("task:e{i:03}"),
                None,
                &format!("text {i:03}"),
                json!({}),
            )
            .await;
        }
        let deny = allow_all(dir.path()).await;
        let t0 = Instant::ORIGIN;
        let mut d = Driver::new(t0);
        let span = MIN * 10;
        let cpu = || {
            let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
            // SAFETY: getrusage fills the struct it is given
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, r.as_mut_ptr()) };
            // SAFETY: filled above
            let r = unsafe { r.assume_init() };
            let us = |t: libc::timeval| t.tv_sec as f64 * 1e6 + t.tv_usec as f64;
            Duration::from_micros((us(r.ru_utime) + us(r.ru_stime)) as u64)
        };
        let before = cpu();
        let mut now = t0;
        while now <= t0 + span {
            if d.next_in(now) == Some(Duration::ZERO) {
                d.step(&db, &[&e], &deny, 0, now).await;
            }
            now += Duration::from_secs(2);
        }
        let used = cpu() - before;
        assert!(!d.chain().any_answering(), "the provider is down");
        let share = used.as_secs_f64() / span.as_secs_f64() * 100.0;
        assert!(
            share < pct,
            "embed-idle-dead-provider: {share:.3} % of one core over 10 virtual minutes (budget {pct} %)"
        );
        tree.stop(&saman::Cancel::new()).await;
    })
}
