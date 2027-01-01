//! Hrafn's budgets on the hub side (Task 15): the index time of a checkout, one saved file, and the query on synthetic
//! stores of 50,000 and 100,000 chunks. Each row is `#[ignore = "timing: …"]`: it runs by itself on the pinned
//! island of the desktop (`cargo test -p ratatoskr --test it --release -- --ignored --nocapture
//! --test-threads 1 timing::`), prints its figures, and asserts the constants below, which are the budget table's.
//!
//! The embedding rows (tokens per second, one question's embedding, VRAM, the stall) are `hrafn-embed/tests/timing.rs`.

use hrafn::{
    Class, CodeStore, KeyKind, Lang, Listed, Query, Scope, VectorCache, missing, refresh, search,
};
use norn::deny::SharedDeny;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The first tier of a project the size of drgnx, in full, without vectors.
const TIER1_FULL_INDEX: Duration = Duration::from_secs(60);
/// A saved file found again by keyword and symbol, after the debounce.
const ONE_FILE_SEARCHABLE: Duration = Duration::from_secs(1);
/// `search/query`, warm (95th percentile): at 50,000 chunks, and at 100,000.
const QUERY_P95: Duration = Duration::from_millis(100);
const QUERY_P95_100K: Duration = Duration::from_millis(200);

/// The fingerprint of the synthetic vectors (a cache file's name and `meta`).
const FP: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const DIMS: usize = 384;
/// Functions per synthetic file; about 5 fit one chunk at the default budget, so a file is 2 chunks.
const FNS: usize = 10;

const VERBS: [&str; 12] = [
    "parse", "render", "retry", "flush", "resolve", "encode", "split", "merge", "probe", "gather",
    "release", "verify",
];
const NOUNS: [&str; 16] = [
    "request", "buffer", "socket", "session", "token", "header", "frame", "window", "project",
    "symbol", "manifest", "timer", "channel", "record", "snapshot", "queue",
];

/// Calls each synthetic function makes to others, with `refs`: 10 functions a file, 2 chunks, so 20 references a
/// chunk, about 1,000,000 at 50,000 chunks.
const CALLS: usize = 4;

/// The name of synthetic file F's function I.
fn fn_name(f: usize, i: usize) -> String {
    let v = VERBS[(f * 7 + i) % VERBS.len()];
    let n = NOUNS[(f * 3 + i * 5) % NOUNS.len()];
    format!("{v}_{n}_{f}_{i}")
}

/// The CALLS functions synthetic function (F, I) calls, of FILES files' functions: drawn Zipf-like (the probability of
/// the function of rank g goes as 1/(g + 1)), the same for the same function.
fn callees(f: usize, i: usize, files: usize) -> Vec<String> {
    let all = (files * FNS) as f64;
    let mut x = ((f * FNS + i) as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..CALLS)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let u = (x >> 11) as f64 / (1u64 << 53) as f64;
            let g = (all.powf(u) as usize)
                .saturating_sub(1)
                .min(files * FNS - 1);
            fn_name(g / FNS, g % FNS)
        })
        .collect()
}

/// The text of synthetic file F: functions of the shapes the fixture's chunks have (a doc line, a signature, a body);
/// with `Some(files)`, each body also calls [`CALLS`] of those files' functions.
fn file_text(f: usize, refs: Option<usize>) -> String {
    let mut s = String::new();
    for i in 0..FNS {
        let v = VERBS[(f * 7 + i) % VERBS.len()];
        let m = NOUNS[(f + i * 11) % NOUNS.len()];
        let name = fn_name(f, i);
        let n = name.split('_').nth(1).unwrap_or_default();
        let calls: String = refs
            .map(|files| {
                callees(f, i, files)
                    .iter()
                    .map(|c| format!("    let _ = {c}(input, limit);\n"))
                    .collect()
            })
            .unwrap_or_default();
        s.push_str(&format!(
            "/// {v} the {n} of the {m} and report what was {v}ed.\nfn {name}(input: &str, limit: usize) -> Result<Vec<String>, Error> {{\n{calls}    let mut out = Vec::new();\n    for part in input.split(',') {{\n        if part.len() > limit {{ return Err(Error::Long(part.to_string())); }}\n        out.push(format!(\"{{}}-{{}}\", part, {i}));\n    }}\n    Ok(out)\n}}\n\n"
        ));
    }
    s
}

fn listed(path: String, text: &str) -> Listed {
    Listed {
        blob: format!("b{}", text.len()),
        path,
        class: Class::Code,
        lang: Lang::RUST,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

/// A unit-ish vector from SEED, the same for the same seed.
fn vector(seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..DIMS)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

/// A store of about CHUNKS chunks (files of synthetic functions) with a vector for each key in its cache (under DIR);
/// with REFS, the functions call each other ([`callees`]) and the store parses them, so it has symbols and references.
/// With PARSED and no REFS it has symbols. Else the store is text only, and it has neither.
async fn synthetic(
    b: &saman::Blocking,
    dir: &Path,
    chunks: usize,
    refs: bool,
    parsed: bool,
) -> (CodeStore, VectorCache) {
    let db = dir.join("code.db");
    let store = if refs || parsed {
        CodeStore::open_with(b, &db, holl::parse_worker::test_parsers(b))
    } else {
        CodeStore::open(b, &db)
    }
    .unwrap();
    let cache = VectorCache::open_writer(b, &dir.join("vectors"), FP, "{}").unwrap();
    let files = chunks / 2;
    // `refresh` drops the files it is not given: each batch is given all the earlier ones too, as unchanged
    let mut all: Vec<Listed> = Vec::new();
    for from in (0..files).step_by(2_000) {
        let to = (from + 2_000).min(files);
        let texts: HashMap<String, String> = (from..to)
            .map(|f| (format!("src/m{f}.rs"), file_text(f, refs.then_some(files))))
            .collect();
        all.extend(texts.iter().map(|(p, t)| listed(p.clone(), t)));
        refresh(
            &store,
            &all,
            &hrafn::read_with(move |_, p| {
                texts
                    .get(p)
                    .map(|t| t.as_bytes().to_vec())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            }),
            &[&cache],
        )
        .await
        .unwrap();
    }
    embed_all(&store, &cache, &mut 1).await;
    (store, cache)
}

/// A vector for every key the store lacks in CACHE, chunks and paths, each from the running SEED.
async fn embed_all(store: &CodeStore, cache: &VectorCache, seed: &mut u64) {
    loop {
        let keys = missing(store, cache, 5_000).await.unwrap();
        if keys.is_empty() {
            break;
        }
        for kind in [KeyKind::Chunk, KeyKind::Path] {
            let rows: Vec<([u8; 32], Vec<f32>)> = keys
                .iter()
                .filter(|(k, _, _)| *k == kind)
                .map(|(_, key, _)| {
                    *seed += 1;
                    (*key, vector(*seed))
                })
                .collect();
            if !rows.is_empty() {
                cache.put(kind, DIMS as u32, &rows).await.unwrap();
            }
        }
    }
}

const QUESTIONS: [&str; 10] = [
    "where do we retry a failed request",
    "how is the session token verified",
    "parse the header of a frame",
    "flush the buffer before the socket closes",
    "resolve_window_3_4",
    "release the queue of a project",
    "what merges a snapshot with the manifest",
    "encode the record for the channel",
    "gather every timer symbol",
    "probe_socket_12_7",
];

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

/// Ask every question ROUNDS times (after one warming round); the sorted times.
async fn ask(
    (store, cache): (&CodeStore, &VectorCache),
    view: hrafn::View,
    vectors: bool,
    rounds: usize,
) -> Vec<Duration> {
    let now = hrafn::now_with(|_, _| None);
    let mut times = Vec::new();
    for round in 0..=rounds {
        for (i, text) in QUESTIONS.iter().enumerate() {
            let q = Query {
                text: (*text).to_string(),
                scope: Scope::Code,
                k: 10,
                path_weight: hrafn::query::PATH_WEIGHT,
                dir_weight: hrafn::query::DIR_WEIGHT,
            };
            let v = vector(10_000 + i as u64);
            let started = stund::real::instant();
            let a = search(
                store,
                &q,
                view,
                vectors.then_some((cache, v.as_slice())),
                &now,
            )
            .await
            .unwrap();
            let took = started.elapsed();
            assert!(!a.hits.is_empty(), "{text}");
            if round > 0 {
                times.push(took);
            }
        }
    }
    times.sort();
    times
}

async fn query_row(b: &saman::Blocking, chunks: usize, budget: Duration) {
    let dir = tempfile::tempdir().unwrap();
    let built = stund::real::instant();
    let (store, cache) = synthetic(b, dir.path(), chunks, false, false).await;
    annall::out_line(&format!("{chunks} chunks built in {:?}", built.elapsed()));
    let keyword = ask((&store, &cache), hrafn::View::Base, false, 6).await;
    let full = ask((&store, &cache), hrafn::View::Base, true, 6).await;
    for (what, t) in [
        ("keyword and symbol only", &keyword),
        ("with vectors", &full),
    ] {
        annall::out_line(&format!(
            "{chunks} chunks, {what}: p50 {:?} p95 {:?} max {:?}",
            percentile(t, 0.5),
            percentile(t, 0.95),
            t.last().unwrap()
        ));
    }
    assert!(
        percentile(&full, 0.95) <= budget,
        "p95 {:?} over {budget:?}",
        percentile(&full, 0.95)
    );
}

#[test]
#[ignore = "timing: search/query p95 at 50,000 chunks"]
fn query_p95_at_50k_chunks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            query_row(b, 50_000, QUERY_P95).await;
        })
    })
    .unwrap()
}

#[test]
#[ignore = "timing: search/query p95 at 100,000 chunks"]
fn query_p95_at_100k_chunks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            query_row(b, 100_000, QUERY_P95_100K).await;
        })
    })
    .unwrap()
}

/// The agent tools at 50,000 chunks with references (the plan's estimates; the ledger has the measurements):
/// `search/symbols` and `search/outline` p95, `search/usages` p95, the map cold (graph built) and warm, the graph cache.
const SYMBOLS_P95: Duration = Duration::from_millis(20);
const OUTLINE_P95: Duration = Duration::from_millis(10);
const USAGES_P95: Duration = Duration::from_millis(50);
const MAP_COLD: Duration = Duration::from_millis(1_000);
const MAP_WARM_P95: Duration = Duration::from_millis(150);
const GRAPH_CACHE_BYTES: usize = 16 << 20;

/// Times of F over ROUNDS calls (after one warming call), sorted.
async fn timed<F, Fut>(rounds: usize, mut f: F) -> Vec<Duration>
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    f(0).await;
    let mut t = Vec::with_capacity(rounds);
    for r in 1..=rounds {
        let started = stund::real::instant();
        f(r).await;
        t.push(started.elapsed());
    }
    t.sort();
    t
}

#[test]
#[ignore = "timing: repo map, usages, symbols and outline at 50,000 chunks"]
fn agent_tools_at_50k_chunks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            use hrafn::map::{MapAsk, repo_map, usages};
            use hrafn::symbols::{Find, Match, find, outline};
            let dir = tempfile::tempdir().unwrap();
            let built = stund::real::instant();
            let (store, _cache) = synthetic(b, dir.path(), 50_000, true, false).await;
            let files = 25_000;
            let refs: i64 = store
                .handle()
                .read(|c| Ok(c.query_row("select sum(n) from ref", [], |r| r.get(0))?))
                .await
                .unwrap();
            annall::out_line(&format!(
                "50000 chunks with {refs} references built in {:?}",
                built.elapsed()
            ));
            let view = hrafn::View::Base;
            let ask = |budget: usize, focus: Vec<String>| MapAsk {
                budget,
                focus,
                names: vec![],
                all: false,
            };

            let started = stund::real::instant();
            let m = repo_map(&store, view, &ask(2_000, vec![])).await.unwrap();
            let cold = started.elapsed();
            assert!(m.built && !m.files.is_empty());
            annall::out_line(&format!(
                "map cold: {cold:?} ({} files, ~{} tokens)",
                m.files.len(),
                m.tokens
            ));
            let cache = hrafn::graph::cache_bytes(&store);
            annall::out_line(&format!(
                "graph cache: {:.1} MB",
                cache as f64 / (1 << 20) as f64
            ));

            let budgets = [1_000, 2_000, 4_000, 8_000];
            let warm = timed(20, |r| {
                let a = ask(
                    budgets[r % 4],
                    vec![format!("src/m{}.rs", (r * 997) % files)],
                );
                let s = &store;
                async move {
                    let m = repo_map(s, view, &a).await.unwrap();
                    assert!(!m.built && m.tokens <= a.budget);
                }
            })
            .await;
            let used = timed(20, |r| {
                let name = fn_name((r * r * 31) % 200, r % FNS);
                let s = &store;
                async move {
                    usages(s, view, &name, Scope::All, 20).await.unwrap();
                }
            })
            .await;
            let syms = timed(40, |r| {
                let (name, mode) = if r % 2 == 0 {
                    (fn_name((r * 613) % files, r % FNS), Match::Exact)
                } else {
                    (
                        format!("{}_{}", VERBS[r % 12], NOUNS[r % 16]),
                        Match::Prefix,
                    )
                };
                let s = &store;
                async move {
                    let f = Find {
                        name,
                        mode,
                        kinds: vec![],
                        glob: None,
                        scope: Scope::All,
                        k: 20,
                    };
                    find(s, view, &f).await.unwrap();
                }
            })
            .await;
            let outlined = timed(40, |r| {
                let path = format!("src/m{}.rs", (r * 389) % files);
                let s = &store;
                async move {
                    assert_eq!(outline(s, view, &path).await.unwrap().entries.len(), FNS);
                }
            })
            .await;
            for (what, t) in [
                ("map warm", &warm),
                ("usages", &used),
                ("symbols", &syms),
                ("outline", &outlined),
            ] {
                annall::out_line(&format!(
                    "{what}: p50 {:?} p95 {:?} max {:?}",
                    percentile(t, 0.5),
                    percentile(t, 0.95),
                    t.last().unwrap()
                ));
            }
            let over: Vec<String> = [
                ("map cold", cold, MAP_COLD),
                ("map warm p95", percentile(&warm, 0.95), MAP_WARM_P95),
                ("usages p95", percentile(&used, 0.95), USAGES_P95),
                ("symbols p95", percentile(&syms, 0.95), SYMBOLS_P95),
                ("outline p95", percentile(&outlined, 0.95), OUTLINE_P95),
            ]
            .iter()
            .filter(|(_, t, b)| t > b)
            .map(|(w, t, b)| format!("{w} {t:?} over {b:?}"))
            .chain(
                (cache > GRAPH_CACHE_BYTES)
                    .then(|| format!("graph cache {cache} over {GRAPH_CACHE_BYTES}")),
            )
            .collect();
            assert!(over.is_empty(), "{over:?}");
        })
    })
    .unwrap()
}

/// A worktree's search (H16 overlay design §7): p95 ≤ 50 ms, and ≤ 1.15× the same query in the base view.
const WORKTREE_P95: Duration = Duration::from_millis(50);
const WORKTREE_RATIO: f64 = 1.15;

/// TREE's version of synthetic file F on LINE: the base's text with a line's own change.
fn line_text(f: usize, line: usize) -> String {
    format!(
        "{}// line {line}: {}\n",
        file_text(f, None),
        VERBS[(f + line) % VERBS.len()]
    )
}

/// Report-only (§11 `worktree-search-p95`): §7's fixture, 50,000 base chunks and 10 resident trees on 2 lines, each
/// differing in about 32 % of the base's files (the measured p50 share), siblings sharing their line's content; the
/// same questions in the base view and in a tree's. The base is parsed as the trees are, so that the two views rank
/// rows of one kind. It prints both and the ratio, and never fails on them; the
/// pinned island judges it. It also shows what `chunk.blob` after `embed_text` costs a row read by id.
#[test]
#[ignore = "timing: search/query p95 in a worktree's view, report only"]
fn worktree_search_p95() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
    let dir = tempfile::tempdir().unwrap();
    let built = stund::real::instant();
    let (store, cache) = synthetic(b, dir.path(), 50_000, false, true).await;
    let files = 25_000;
    let mut trees = Vec::new();
    for n in 0..10 {
        let line = n / 5;
        let t = store
            .tree_open(
                &format!("wt-{n}"),
                &format!("/w/{n}"),
                "/g",
                hrafn::DoorKind::Cli,
            )
            .await
            .unwrap();
        for f in (0..files).filter(|f| (f * 31 + line * 17) % 100 < 32) {
            let text = line_text(f, line);
            let path = format!("src/m{f}.rs");
            let (chunks, symbols) =
                hrafn::chunk::chunk_file(b,
                    &holl::parse_worker::test_set(b),
                    &path,
                    Lang::RUST,
                    false,
                    &text,
                    hrafn::chunk::BUDGET,
                );
            let chunks = chunks
                .into_iter()
                .map(|c| {
                    let (_, key) = hrafn::chunk::embed_text_and_key(&c);
                    hrafn::ChunkIn {
                        start: c.start,
                        end: c.end,
                        line_start: c.line_start,
                        line_end: c.line_end,
                        symbol: c.symbol,
                        key,
                        embed: c.embed,
                        embed_text: c.embed_text,
                        symbols: c.fts.symbols,
                        doc: c.fts.doc,
                        body: c.fts.body,
                    }
                })
                .collect();
            let symbols = symbols
                .into_iter()
                .map(|y| hrafn::SymbolIn {
                    name: y.name,
                    kind: y.kind,
                    start: y.start,
                    end: y.end,
                    chunk: y.chunk as usize,
                    definer: y.definer,
                    doc1: y.doc1,
                    line_start: y.line_start,
                    line_end: y.line_end,
                    sig: y.sig,
                })
                .collect();
            let row = hrafn::FileRow {
                path,
                blob: Some(format!("l{line}-{f}")),
                class: "code".into(),
                lang: "rust".into(),
                generated: false,
                size: text.len() as u64,
                indexed_at: 1,
                parsed: true,
            };
            store
                .write_file(hrafn::View::Tree(t), row, chunks, symbols)
                .await
                .unwrap();
        }
        trees.push(t);
    }
    embed_all(&store, &cache, &mut 1_000_000).await;
    annall::out_line(&format!(
        "50,000 chunks and 10 trees built in {:?}",
        built.elapsed()
    ));
    let base = ask((&store, &cache), hrafn::View::Base, true, 6).await;
    let tree = ask((&store, &cache), hrafn::View::Tree(trees[7]), true, 6).await;
    let (b, t) = (percentile(&base, 0.95), percentile(&tree, 0.95));
    annall::out_line(&format!(
        "base view: p50 {:?} p95 {b:?}; worktree view: p50 {:?} p95 {t:?}; ratio {:.2} (targets {WORKTREE_P95:?}, \
         {WORKTREE_RATIO})",
        percentile(&base, 0.5),
        percentile(&tree, 0.5),
        t.as_secs_f64() / b.as_secs_f64()
    ));
})).unwrap()
}

/// The text files of drgnx's own checkout (this crate's workspace and the Lisp), as a project's listing.
fn checkout_files(b: &saman::Blocking) -> Vec<(String, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = [
        "core",
        "modules",
        "wb",
        "harness",
        "docs",
        "crates",
        "bin",
        "test/unit",
    ]
    .iter()
    .map(|d| root.join(d))
    .collect();
    while let Some(d) = stack.pop() {
        let Ok(rd) = eitri::fs::read_dir(b, &d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if eitri::fs::is_dir(b, &p) {
                if name != "target" && !name.starts_with('.') {
                    stack.push(p);
                }
            } else if ["el", "rs", "md"]
                .iter()
                .any(|x| name.ends_with(&format!(".{x}")))
            {
                let rel = p
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.push((rel, p));
            }
        }
    }
    out.sort();
    out
}

fn lang_of(path: &str) -> (Lang, Class) {
    match path.rsplit('.').next() {
        Some("el") => (Lang::parse("elisp"), Class::Code),
        Some("rs") => (Lang::RUST, Class::Code),
        _ => (Lang::MARKDOWN, Class::Docs),
    }
}

#[test]
#[ignore = "timing: tier 1 of a drgnx checkout, and one saved file"]
fn tier1_of_a_checkout_and_one_saved_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let files = checkout_files(b);
            let texts: HashMap<String, Vec<u8>> = files
                .iter()
                .filter_map(|(rel, p)| eitri::fs::read(b, p).ok().map(|b| (rel.clone(), b)))
                .collect();
            let mut list: Vec<Listed> = texts
                .iter()
                .map(|(rel, b)| {
                    let (lang, class) = lang_of(rel);
                    Listed {
                        path: rel.clone(),
                        blob: format!("b{}", b.len()),
                        class,
                        lang,
                        generated: false,
                        embed: true,
                        size: b.len() as u64,
                        digest: None,
                        parsed: true,
                    }
                })
                .collect();
            list.sort_by(|a, b| a.path.cmp(&b.path));
            let dir = tempfile::tempdir().unwrap();
            let store = CodeStore::open(b, &dir.path().join("code.db")).unwrap();
            let started = stund::real::instant();
            let read = {
                let texts = texts.clone();
                hrafn::read_with(move |_, p| {
                    texts
                        .get(p)
                        .cloned()
                        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                })
            };
            let r = refresh(&store, &list, &read, &[]).await.unwrap();
            let full = started.elapsed();
            annall::out_line(&format!(
                "tier 1 of {} files, {} chunks: {full:?}",
                list.len(),
                r.chunks_written
            ));
            assert!(
                full <= TIER1_FULL_INDEX,
                "{full:?} over {TIER1_FULL_INDEX:?}"
            );

            // one saved file: its blob changes, tier 1 reads it again, and its new name is found by symbol and keyword
            let mut texts = texts;
            let target = "crates/hub/hrafn/src/lib.rs".to_string();
            let mut text = texts[&target].clone();
            // made here, so that only the saved file has the name: this file is in the listing too
            let symbol = ["drgnx_bench", "brand_new_symbol"].join("_");
            text.extend_from_slice(format!("\nfn {symbol}() {{}}\n").as_bytes());
            texts.insert(target.clone(), text);
            for l in &mut list {
                if l.path == target {
                    l.blob = "changed".into();
                }
            }
            let read = hrafn::read_with(move |_, p| {
                texts
                    .get(p)
                    .cloned()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            });
            let started = stund::real::instant();
            refresh(&store, &list, &read, &[]).await.unwrap();
            let a = search(
                &store,
                &Query {
                    text: symbol.clone(),
                    scope: Scope::Code,
                    k: 5,
                    path_weight: hrafn::query::PATH_WEIGHT,
                    dir_weight: hrafn::query::DIR_WEIGHT,
                },
                hrafn::View::Base,
                None,
                &hrafn::now_with(|_, _| None),
            )
            .await
            .unwrap();
            let saved = started.elapsed();
            annall::out_line(&format!("one saved file, to its symbol found: {saved:?}"));
            assert_eq!(a.hits[0].path, target);
            assert!(
                saved <= ONE_FILE_SEARCHABLE,
                "{saved:?} over {ONE_FILE_SEARCHABLE:?}"
            );

            // what the references add to the store: the pages of `ref` and its index against the rest (reported)
            let (total, refs): (i64, i64) = store
                .handle()
                .read(|c| {
                    let pages: i64 = c.query_row("pragma page_count", [], |r| r.get(0))?;
                    let page: i64 = c.query_row("pragma page_size", [], |r| r.get(0))?;
                    let refs: i64 = c.query_row(
                    "select coalesce(sum(pgsize), 0) from dbstat where name in ('ref', 'ref_name')",
                    [],
                    |r| r.get(0),
                )?;
                    Ok((pages * page, refs))
                })
                .await
                .unwrap();
            annall::out_line(&format!(
                "store {total} bytes, of which references {refs}: +{:.1} % over the rest",
                refs as f64 * 100.0 / (total - refs) as f64
            ));
        })
    })
    .unwrap()
}

/// The hub's steps around a Symbol search's index lookup in a git project of 25,000 synthetic files (50,000 chunks,
/// with references), each timed over ROUNDS calls: the freshness check before a query, the view, the lookup itself and
/// the answer's lag. Their sum is what `search/usages` costs before its first row can be drawn (spec §8: the Symbol
/// view's first rows within 50 ms).
#[test]
#[ignore = "timing: the steps of search/usages in a project of 50,000 chunks"]
fn usages_steps_at_50k_chunks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            use muninn::search::project::{Project, ProjectSpec};
            let files = 25_000;
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("p");
            eitri::fs::create_dir_all_async(root.join("src"))
                .await
                .unwrap();
            for f in 0..files {
                eitri::fs::write_async(
                    root.join(format!("src/m{f}.rs")),
                    file_text(f, Some(files)),
                )
                .await
                .unwrap();
            }
            for args in [
                &["init", "-q"][..],
                &["add", "-A"],
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "one",
                ],
            ] {
                let st = holl::proc::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .status_async()
                    .await
                    .unwrap();
                assert!(st.success(), "git {args:?}");
            }
            let (state, home) = (dir.path().join("state"), dir.path().join("home"));
            eitri::fs::create_dir_all_async(&home).await.unwrap();
            let p = Project::open(ProjectSpec {
                door: std::sync::Arc::new(norn::project::Door::in_dir(b, &state)),
                root: root.clone(),
                caches: muninn::search::caches::Caches::new(&state),
                state,
                deny: SharedDeny::load(b, &home, &home.join(".config/drgnx")),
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
            let built = stund::real::instant();
            let r = p.refresh_now().await.unwrap();
            annall::out_line(&format!(
                "tier 1: {} chunks in {:?}",
                r.chunks_written,
                built.elapsed()
            ));
            let name = fn_name(0, 0);
            let rounds = 100;
            let fresh = timed(rounds, |_| async {
                p.fresh_for_query().await.unwrap();
            })
            .await;
            let view = timed(rounds, |_| async {
                p.view_for(&root, false).await.unwrap();
            })
            .await;
            let lookup = timed(rounds, |_| async {
                hrafn::map::usages(p.store(), hrafn::View::Base, &name, Scope::All, 100)
                    .await
                    .unwrap();
            })
            .await;
            let lag = timed(rounds, |_| async {
                p.rows_lag(hrafn::View::Base).await.unwrap();
            })
            .await;
            for (what, t) in [
                ("fresh_for_query", &fresh),
                ("view_for", &view),
                ("usages", &lookup),
                ("lag", &lag),
            ] {
                annall::out_line(&format!(
                    "{what}: p50 {:?} p95 {:?} max {:?}",
                    percentile(t, 0.5),
                    percentile(t, 0.95),
                    t.last().unwrap()
                ));
            }
        })
    })
    .unwrap()
}
