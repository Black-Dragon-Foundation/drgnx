//! How fresh vectors are (Hrafn redesign, "vectors as fresh as grep"): the figures the query-time embedding and the
//! warm engine are sized from. One `#[ignore = "timing: …"]` row, on the real clock, with the real llama.cpp engine
//! and model on a GPU, against a project made of this checkout's `crates/hub/hrafn/src`:
//!
//! - **edit to fresh vector:** one new function saved, then tier 1, tier 2 and a vector query that finds it by
//!   meaning; today a watched project adds the save debounce (`SAVE_DEBOUNCE`) before tier 1;
//! - **the query with 0, 1, 10 and 100 dirty chunks** (tier 2 paused, so they stay behind), and what embedding those
//!   chunks costs, which is what a query that embeds them first would add;
//! - **the engine's cold start** (its process, the model's load and the self-check) against a warm question.
//!
//! It prints its figures and asserts only that the vector query finds the new text: the figures set the budgets.
//! Run it alone on the machine's GPU: `cargo test -p ratatoskr --features test-hooks --test it --release --
//! --ignored --nocapture --test-threads 1 fresh_timing::` (the filter is the only test that runs), with `DRGNX_TEST_ENGINE` (the engine's `llama-server`),
//! `DRGNX_TEST_GGUF` (the default model's GGUF) and `DRGNX_TEST_DEVICE` (the llama.cpp device: `ROCm0`, `CUDA0`);
//! `DRGNX_TEST_CORPUS` names the corpus folder when the binary runs away from the checkout it was built in, and
//! `DRGNX_TEST_REQUEST_TOKENS` one request's token budget when it is to be compared with the hub's.

use hrafn::{Query, Scope, missing, search};
use muninn::search::EMBED_TEXT_VERSION;
use muninn::search::engine::{EngineSpec, LocalEngine, SelfCheck};
use muninn::search::project::{Project, ProjectSpec, SAVE_DEBOUNCE};
use muninn::search::send::{Gate, NotOfFiles};
use muninn::search::sources::{DocSource, Source};
use norn::deny::SharedDeny;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

/// The longest the first index of the corpus may take before the row fails.
const INDEX_LIMIT: Duration = Duration::from_secs(1800);
/// The longest tier 2 may take over one edit's keys before the row fails.
const FILL_LIMIT: Duration = Duration::from_secs(300);

fn var(name: &str) -> String {
    stig::var(name).unwrap_or_else(|| panic!("{name} is not set (the module's doc)"))
}

fn out(line: &str) {
    annall::out_line(line);
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// A git repository at DIR of this checkout's `crates/hub/hrafn/src` (its `.rs` files, as `src/…`), or of
/// `DRGNX_TEST_CORPUS` when set (a binary built in a container runs elsewhere, where its build path does not exist).
fn corpus(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let from = stig::var_os("DRGNX_TEST_CORPUS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../hrafn/src"),
        PathBuf::from,
    );
    let mut stack = vec![from.clone()];
    let mut files = Vec::new();
    while let Some(d) = stack.pop() {
        for e in eitri::fs::read_dir(b, &d).unwrap().flatten() {
            let p = e.path();
            if eitri::fs::is_dir(b, &p) {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let rel = format!("src/{}", p.strip_prefix(&from).unwrap().display());
                let to = dir.join(&rel);
                eitri::fs::create_dir_all(b, to.parent().unwrap()).unwrap();
                eitri::fs::write(b, &to, eitri::fs::read(b, &p).unwrap()).unwrap();
                files.push(rel);
            }
        }
    }
    files.sort();
    git(b, dir, &["init", "-q"]);
    git(b, dir, &["add", "-A"]);
    git(b, dir, &["commit", "-q", "-m", "corpus"]);
    files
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
        ubatch: stig::var("DRGNX_TEST_REQUEST_TOKENS")
            .map_or(hrafn_embed::models::QWEN3_MAX_TOKENS, |v| {
                v.parse().unwrap()
            }),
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
        keep_warm: muninn::search::engine::KeepWarm::OnDemand,
    }))
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

/// The keys tier 2 still lacks for E's model.
async fn behind(p: &Project, e: &LocalEngine) -> usize {
    let cache = p.cache(&e.identity()).await.unwrap();
    missing(p.store(), &cache, 100_000).await.unwrap().len()
}

/// Until tier 2 has every key, or LIMIT (the row fails then); how long it took.
async fn filled(p: &Project, e: &LocalEngine, limit: Duration) -> Duration {
    let started = stund::real::instant();
    let mut rx = p.status();
    loop {
        if behind(p, e).await == 0 {
            return started.elapsed();
        }
        let left = limit.saturating_sub(started.elapsed());
        assert!(
            !left.is_zero(),
            "tier 2 still lacks {} keys after {limit:?}: {:?}",
            behind(p, e).await,
            p.status().borrow().tier2
        );
        // a published status (a batch filled, a state) is the next look; the timeout bounds a failure only, and the
        // assert above reports it at the next turn
        drop(stund::timeout(left, rx.changed()).await);
    }
}

/// One question the way `search/query` asks it: the question's vector from the engine, then the lists.
async fn ask(p: &Project, e: &LocalEngine, text: &str) -> (hrafn::Answer, Duration, Duration) {
    let started = stund::real::instant();
    let q = Query {
        text: text.to_string(),
        scope: Scope::Code,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    };
    let v = e
        .embed_query(text, Some(Scope::Code.instruction()))
        .await
        .unwrap();
    let embedded = started.elapsed();
    let cache = p.cache(&e.identity()).await.unwrap();
    let a = search(
        p.store(),
        &q,
        hrafn::View::Base,
        Some((&cache, v.as_slice())),
        &hrafn::now_with(|_, _| None),
    )
    .await
    .unwrap();
    (a, embedded, started.elapsed())
}

const QUESTIONS: [&str; 5] = [
    "when is a refresh due after files were saved",
    "rank the hits of several lists into one",
    "read the vectors of a pack file",
    "which chunks still have no vector",
    "split a source file into chunks at its definitions",
];

/// The new function of the edit row, and a question that shares none of its words.
const NEW_FN: &str = "\n/// Packs the shirts, the socks and the toothbrush into the travel bag the night ahead of the holiday.\n\
pub fn fill_the_suitcase(bag: &mut Vec<String>) {\n    for thing in [\"shirt\", \"sock\", \"toothbrush\"] {\n        \
bag.push(thing.to_string());\n    }\n}\n";
const NEW_FN_QUESTION: &str = "put clothes in luggage for a vacation trip";

fn append(b: &saman::Blocking, root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    let mut t = eitri::fs::read_to_string(b, &p).unwrap();
    t.push_str(text);
    eitri::fs::write(b, &p, t).unwrap();
}

#[test]
#[ignore = "timing: edit to fresh vector, the query with dirty chunks, the engine's cold start (a GPU and the engine)"]
fn edit_to_vector_and_engine_start() {
    saman::entry(|b| saman::Executor::new(4).unwrap().drive(async move {
        let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = home.path().join("src/hrafn");
        eitri::fs::create_dir_all_async(&root).await.unwrap();
        let files = corpus(b, &root);
        let e = engine();
        let p = Project::open(ProjectSpec {
            door: Arc::new(norn::project::Door::in_dir(b, state.path())),
            root: root.clone(),
            caches: muninn::search::caches::Caches::new(state.path()),
            state: state.path().to_path_buf(),
            deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
            parsers: holl::parse_worker::test_parsers(b),
            config: hrafn::Config::default(),
            embedders: Vec::new(),
            power_root: PathBuf::from("/nonexistent"),
            base: None,
            #[cfg(feature = "test-hooks")]
            test_permits: None,
            // a timing row: the store judges its own disk
            #[cfg(feature = "test-hooks")]
            test_pressure: None,
        })
        .await
        .unwrap();
        let t1 = stund::real::instant();
        let r = p.refresh_now().await.unwrap();
        out(&format!(
            "corpus: {} files, {} chunks; tier 1 {}",
            files.len(),
            r.chunks_written,
            ms(t1.elapsed())
        ));
        let source: Arc<dyn Source> = Arc::new(DocSource::new(e.clone()));
        p.add_sources(vec![source]);
        p.start_tier2();
        let first = filled(&p, &e, INDEX_LIMIT).await;
        out(&format!(
            "first index (the engine's start included): {:.1} s, {:.1} chunks/s",
            first.as_secs_f64(),
            r.chunks_written as f64 / first.as_secs_f64()
        ));

        // the engine's cold start against a warm question
        let mut warm = Vec::new();
        for i in 0..21 {
            let started = stund::real::instant();
            e.embed_query(QUESTIONS[i % QUESTIONS.len()], Some(Scope::Code.instruction()))
                .await
                .unwrap();
            if i > 0 {
                warm.push(started.elapsed());
            }
        }
        warm.sort();
        e.close().await;
        let started = stund::real::instant();
        e.embed_query(QUESTIONS[0], Some(Scope::Code.instruction()))
            .await
            .unwrap();
        let cold = started.elapsed();
        out(&format!(
            "engine: cold start to a question's vector {} (process, model, self-check); warm question p50 {} p95 {}",
            ms(cold),
            ms(percentile(&warm, 0.5)),
            ms(percentile(&warm, 0.95))
        ));

        // one edit: a new function saved, until a vector query finds it by meaning
        let target = "src/fresh.rs";
        let saved = stund::real::instant();
        append(b, &root, target, NEW_FN);
        let t1 = stund::real::instant();
        p.refresh_now().await.unwrap();
        let tier1 = t1.elapsed();
        let tier2 = filled(&p, &e, FILL_LIMIT).await;
        let (a, _, query) = ask(&p, &e, NEW_FN_QUESTION).await;
        let total = saved.elapsed();
        let found = a.hits.iter().find(|h| {
            h.path == target && h.preview.contains("fill_the_suitcase") && h.routes.contains(&"vector")
        });
        assert!(
            found.is_some(),
            "the vector query finds the new function: {:#?}",
            a.hits
        );
        out(&format!(
            "edit to fresh vector: {} (tier 1 {}, tier 2 {}, the query {}); a watched project waits {:?} more first",
            ms(total),
            ms(tier1),
            ms(tier2),
            ms(query),
            SAVE_DEBOUNCE
        ));

        // the query with N dirty chunks (tier 2 paused, so they stay behind), and what embedding them costs
        p.pause().await.unwrap();
        let mut next = 0;
        for n in [0usize, 1, 10, 100] {
            for _ in 0..n {
                let rel = &files[next % files.len()];
                append(b,
                    &root,
                    rel,
                    &format!("\n/// A dirty function, number {next}.\npub fn dirty_{next}() -> u32 {{\n    {next}\n}}\n"),
                );
                next += 1;
            }
            p.refresh_now().await.unwrap();
            let cache = p.cache(&e.identity()).await.unwrap();
            let dirty = missing(p.store(), &cache, 100_000).await.unwrap();
            let mut times = Vec::new();
            for round in 0..5 {
                for q in QUESTIONS {
                    let (_, _, took) = ask(&p, &e, q).await;
                    if round > 0 {
                        times.push(took);
                    }
                }
            }
            times.sort();
            let texts: Vec<String> = dirty.iter().map(|(_, _, t)| t.clone()).collect();
            let started = stund::real::instant();
            if !texts.is_empty() {
                e.embed_docs(&texts, &gate()).await.unwrap();
            }
            let embed = started.elapsed();
            out(&format!(
                "{n} functions changed, {} keys behind: query p50 {} p95 {}; embedding those keys {}",
                dirty.len(),
                ms(percentile(&times, 0.5)),
                ms(percentile(&times, 0.95)),
                ms(embed)
            ));
            p.resume().await.unwrap();
            filled(&p, &e, FILL_LIMIT).await;
            p.pause().await.unwrap();
        }
        e.close().await;
    })).unwrap()
}
