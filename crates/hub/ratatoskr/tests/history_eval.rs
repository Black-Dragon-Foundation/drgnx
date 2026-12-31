//! The history eval's run (Hrafn Task 27f, the ship check): the questions of `hrafn/eval/drgnx/history.jsonl` asked of
//! this checkout's history the way `search/commits` asks them (k = 5, the keyword, vector and path routes), with the
//! real llama.cpp engine and model on a GPU. It prints the recall at 5 per kind and each miss, and fails under
//! `hrafn::eval::history::HISTORY_FLOOR`.
//!
//! One `#[ignore = "eval: …"]` row. Run it alone on the machine's GPU, like `fresh_timing`: `DRGNX_TEST_ENGINE`,
//! `DRGNX_TEST_GGUF` and `DRGNX_TEST_DEVICE` name the engine, the model and the device. `DRGNX_TEST_REPO` is the
//! repository asked (this checkout by default), `DRGNX_TEST_HISTORY_SET` the set (this checkout's by default), and
//! `DRGNX_TEST_HISTORY_STATE` a state folder kept between runs: the history and its vectors are made there once (every
//! message and hunk of the history: the long part), and a later run embeds only the commits added since.

use hrafn::eval::history::{HISTORY_FLOOR, HISTORY_K, passes, read_history, score};
use hrafn::work::{After, Needs};
use muninn::search::EMBED_TEXT_VERSION;
use muninn::search::engine::{EngineSpec, LocalEngine, SelfCheck};
use muninn::search::history::CommitsQuery;
use muninn::search::project::{Project, ProjectSpec};
use muninn::search::send::{Gate, NotOfFiles};
use muninn::search::sources::{DocSource, Source};
use norn::deny::SharedDeny;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

/// The keys one embed request of the backfill takes.
const FILL_BATCH: usize = 512;

fn var(name: &str) -> String {
    stig::var(name).unwrap_or_else(|| panic!("{name} is not set (the module's doc)"))
}

fn out(line: &str) {
    annall::out_line(line);
}

/// The engine as the hub makes it for the default model, from the row's variables.
fn engine() -> Arc<LocalEngine> {
    let gguf = hrafn_embed::default_gguf();
    Arc::new(LocalEngine::new(EngineSpec {
        serves: Default::default(),
        make_room: None,
        exe: PathBuf::from(var("DRGNX_TEST_ENGINE")),
        gguf: PathBuf::from(var("DRGNX_TEST_GGUF")),
        record: (gguf.record)(EMBED_TEXT_VERSION),
        label: format!("the engine ({} on the row's device)", gguf.id),
        ctx: hrafn_embed::models::QWEN3_MAX_TOKENS,
        ubatch: hrafn_embed::models::QWEN3_MAX_TOKENS,
        idle: muninn::search::engine::IDLE,
        selfcheck: gguf
            .selfcheck()
            .map(|(text, vector)| SelfCheck { text, vector }),
        device: Some(var("DRGNX_TEST_DEVICE")),
        limits: muninn::search::engine_limits::Limits::default(),
        systemd: None,
        hold: None,
        free: Some(Arc::new(muninn::search::engine_hold::free_native)),
        devices: Default::default(),
        keep_warm: muninn::search::engine::KeepWarm::Always,
    }))
}

fn path_var(name: &str, default: PathBuf) -> PathBuf {
    stig::var_os(name).map_or(default, PathBuf::from)
}

#[test]
#[ignore = "eval: the history questions' recall at 5 (a GPU and the engine; the module's doc)"]
fn history_questions_recall_at_5() {
    saman::entry(|b| {
        saman::Executor::new(4).unwrap().drive(async move {
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
            let repo = path_var("DRGNX_TEST_REPO", manifest.join("../../.."));
            let set_path = path_var(
                "DRGNX_TEST_HISTORY_SET",
                manifest.join("../hrafn/eval/drgnx/history.jsonl"),
            );
            let (scratch, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let state = path_var("DRGNX_TEST_HISTORY_STATE", scratch.path().to_path_buf());
            let e = engine();
            let p = Project::open(ProjectSpec {
                door: Arc::new(norn::project::Door::in_dir(b, &state)),
                root: eitri::fs::canonicalize_async(&repo).await.unwrap(),
                caches: muninn::search::caches::Caches::new(&state),
                state,
                deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
                parsers: holl::parse_worker::test_parsers(b),
                config: hrafn::Config::default(),
                embedders: Vec::new(),
                power_root: PathBuf::from("/nonexistent"),
                base: None,
                #[cfg(feature = "test-hooks")]
                test_permits: None,
                #[cfg(feature = "test-hooks")]
                test_pressure: Some(urdr::pressure::Limits::never_moved()),
            })
            .await
            .unwrap();
            let source: Arc<dyn Source> = Arc::new(DocSource::new(e.clone()));
            p.add_sources(vec![source]);
            let t = stund::real::instant();
            let r = p.history_sync().await.unwrap();
            let h = p.history().await.unwrap();
            let counts = h.counts().await.unwrap();
            out(&format!(
                "history: {} commits read of {} listed in {:.1} s; {} commits, {} hunks, {} keys",
                r.read,
                r.listed,
                t.elapsed().as_secs_f64(),
                counts.commits,
                counts.hunks,
                counts.keys
            ));
            let id = e.identity();
            let cache = p.cache(&id).await.unwrap();
            let (t, mut embedded) = (stund::real::instant(), 0usize);
            loop {
                let items = h
                    .window(&cache, &After::Start, FILL_BATCH as u32)
                    .await
                    .unwrap()
                    .items;
                let Some(&(kind, _, _)) = items.first() else {
                    break;
                };
                let texts: Vec<String> = items.iter().map(|(_, _, t)| t.clone()).collect();
                let vectors = e.embed_docs(&texts, &gate()).await.unwrap();
                let rows: Vec<([u8; 32], Vec<f32>)> = items
                    .iter()
                    .zip(vectors)
                    .map(|((_, k, _), v)| (*k, v))
                    .collect();
                cache.put(kind, id.record.dims, &rows).await.unwrap();
                embedded += rows.len();
            }
            out(&format!(
                "embedded {embedded} keys in {:.1} s (the rest were in the state's cache)",
                t.elapsed().as_secs_f64()
            ));
            let set = read_history(b, &set_path).unwrap();
            let mut answers: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for q in &set {
                let v = e.embed_query(&q.query, None).await.unwrap();
                let hits = h
                    .commits(
                        &CommitsQuery {
                            query: Some(q.query.clone()),
                            k: HISTORY_K,
                            ..CommitsQuery::default()
                        },
                        Some((&cache, v.as_slice())),
                    )
                    .await
                    .unwrap();
                let shas: Vec<String> = hits.into_iter().map(|c| c.sha).collect();
                out(&format!(
                    "{} {} ({}): {}; wanted {} of {}",
                    if passes(q, &shas) { "ok  " } else { "MISS" },
                    q.id,
                    q.kind,
                    shas.iter()
                        .map(|s| &s[..9.min(s.len())])
                        .collect::<Vec<_>>()
                        .join(" "),
                    q.need,
                    q.shas.join(" ")
                ));
                answers.insert(q.id.clone(), shas);
            }
            let report = score(&set, &answers);
            for (kind, (hit, n)) in &report.kinds {
                out(&format!("recall@5 {kind}: {hit}/{n}"));
            }
            out(&format!(
                "recall@5: {:.3} over {} questions; misses: {}",
                report.recall(),
                set.len(),
                report.misses.join(" ")
            ));
            e.close().await;
            assert!(
                report.recall() >= HISTORY_FLOOR,
                "recall@5 {:.3} is under {HISTORY_FLOOR}",
                report.recall()
            );
        })
    })
    .unwrap();
}
