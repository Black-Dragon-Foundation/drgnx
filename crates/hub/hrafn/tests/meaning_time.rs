//! How long the search part of a question by meaning takes with vectors of the default model's width: the count of what lags,
//! the scan, the lists and their fusion, for a question vector that is given (the engine's own time is in
//! `ratatoskr/tests/fresh_timing.rs`). One question, four at once, and both while a pass writes vectors; about the main
//! checkout and about a worktree over it. Each row is `#[ignore = "timing: …"]`: it runs on request, by itself, in a release
//! build, and prints its figures.
//!
//! test-pattern: timing (E): real time on a synthetic store; nothing here is a correctness row.

use hrafn::query::{Query, Scope, search};
use hrafn::{
    Class, CodeStore, DoorKind, FileRow, KeyKind, Lang, Listed, TreeId, VectorCache, View, lag,
    missing, refresh,
};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const FP: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
/// The width of the default model's vectors.
const DIMS: usize = 1024;
/// The vectors in the cache, which all projects and worktrees share.
const VECTORS: usize = 175_000;
/// The files of the worktree that differ from the main checkout.
const DIFFERS: usize = 460;
/// The chunks with no vector when the pass begins.
const LACKS: usize = 6_000;
/// The pass writes this many vectors at a time, and then waits: about 40 in a second, the rate of a fast graphics card.
const WRITES: usize = 8;
const EVERY: Duration = Duration::from_millis(200);
/// The bound of a question by meaning, the engine's part included.
const BOUND: Duration = Duration::from_secs(1);

const WORDS: [&str; 16] = [
    "request", "buffer", "socket", "session", "token", "header", "frame", "window", "project",
    "symbol", "manifest", "timer", "channel", "record", "snapshot", "queue",
];
const QUESTIONS: [&str; 6] = [
    "where do we retry a failed request",
    "how is the session token verified",
    "flush the buffer before the socket closes",
    "release the queue of a project",
    "what merges a snapshot with the manifest",
    "encode the record for the channel",
];

fn out(line: &str) {
    annall::out_line(line);
}

/// The next of a fixed row of numbers.
fn next(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

fn vector(seed: u64) -> Vec<f32> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..DIMS)
        .map(|_| (next(&mut x) >> 40) as f32 / (1u64 << 23) as f32 - 1.0)
        .collect()
}

/// The text of file F in version V, of PARTS chunks: each has the words of the questions, and a line that fills it.
fn text(f: usize, v: usize, parts: usize) -> String {
    let mut x = (f as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let fill = "-".repeat(hrafn::chunk::BUDGET * 2 / 3);
    let mut s = String::new();
    for part in 0..parts {
        s.push_str(&format!("file {f} part {part} version {v}\n"));
        for _ in 0..8 {
            for _ in 0..8 {
                s.push_str(WORDS[(next(&mut x) >> 20) as usize % WORDS.len()]);
                s.push(' ');
            }
            s.push('\n');
        }
        s.push_str(&fill);
        s.push('\n');
    }
    s
}

fn path(f: usize) -> String {
    format!("src/d{}/m{f}.txt", f % 97)
}

fn listed(f: usize, parts: usize) -> Listed {
    let text = text(f, 0, parts);
    Listed {
        path: path(f),
        blob: format!("b{f}"),
        class: Class::Code,
        lang: Lang::Text,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

/// Vectors for the first keys that lack one, in requests of 5,000, until only LEFT are without.
async fn embed_until(store: &CodeStore, cache: &VectorCache, left: usize, seed: &mut u64) {
    loop {
        let keys = missing(store, cache, 5_000 + left as u32).await.unwrap();
        if keys.len() <= left {
            return;
        }
        for kind in [KeyKind::Chunk, KeyKind::Path] {
            let rows: Vec<([u8; 32], Vec<f32>)> = keys[..keys.len() - left]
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

/// The worktree's own text of file F.
async fn differ(store: &CodeStore, tree: TreeId, f: usize, parts: usize) {
    let (p, t) = (path(f), text(f, 1, parts));
    let (size, at) = (t.len() as u64, p.clone());
    let (chunks, _) = crate::on_class(move |b| {
        let set = hrafn::chunk::ParserSet::text_only();
        hrafn::chunk::chunk_file(b, &set, &at, Lang::Text, false, &t, hrafn::chunk::BUDGET)
    })
    .await;
    let chunks = chunks
        .into_iter()
        .map(|c| hrafn::ChunkIn {
            key: hrafn::chunk::embed_text_and_key(&c).1,
            start: c.start,
            end: c.end,
            line_start: c.line_start,
            line_end: c.line_end,
            symbol: c.symbol,
            embed: c.embed,
            embed_text: c.embed_text,
            symbols: c.fts.symbols,
            doc: c.fts.doc,
            body: c.fts.body,
        })
        .collect();
    let row = FileRow {
        path: p,
        blob: Some(format!("w{f}")),
        class: "code".into(),
        lang: "text".into(),
        generated: false,
        size,
        indexed_at: 1,
        parsed: true,
    };
    let view = View::Tree(tree);
    store.write_file(view, row, chunks, vec![]).await.unwrap();
}

/// One question as the hub asks it once the engine gave its vector: what lags (is the engine worth a question?), and the
/// lists. How long each took.
async fn ask(store: &CodeStore, cache: &VectorCache, view: View, i: usize) -> (Duration, Duration) {
    let q = Query {
        text: QUESTIONS[i % QUESTIONS.len()].to_string(),
        scope: Scope::Code,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    };
    let v = vector(9_000_000 + (i % QUESTIONS.len()) as u64);
    let now = hrafn::now_with(|_, _| None);
    let begun = stund::real::instant();
    lag(store, Some(cache), View::Base).await.unwrap();
    let counted = begun.elapsed();
    let a = search(store, &q, view, Some((cache, v.as_slice())), &now)
        .await
        .unwrap();
    assert!(!a.hits.is_empty() && a.model.is_some());
    (counted, begun.elapsed())
}

/// The figures of TIMES in a line under WHAT; the slowest.
fn say(what: &str, mut times: Vec<(Duration, Duration)>) -> Duration {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let first = times[0].1;
    let count = times.iter().map(|t| t.0).max().unwrap();
    times.sort_by_key(|t| t.1);
    let slowest = times[times.len() - 1].1;
    out(&format!(
        "{what:<42} n {:>3} median {:>7.1} ms  slowest {:>7.1} ms  first {:>7.1} ms  the first count at most {:>7.1} ms",
        times.len(),
        ms(times[times.len() / 2].1),
        ms(slowest),
        ms(first),
        ms(count)
    ));
    slowest
}

/// The rows of one state of the store: each view alone, and four at once (two about each view).
async fn rows(store: &Arc<CodeStore>, cache: &Arc<VectorCache>, tree: TreeId, state: &str) {
    for (name, view) in [
        ("main checkout", View::Base),
        ("worktree", View::Tree(tree)),
    ] {
        let mut one = Vec::new();
        for i in 0..20 {
            one.push(ask(store, cache, view, i).await);
            stund::real::sleep(Duration::from_millis(40)).await;
        }
        check(say(&format!("{state}, one question, {name}"), one));
    }
    let mut four = Vec::new();
    for i in 0..8 {
        let asked: Vec<_> = (0..4)
            .map(|n| {
                let (s, c) = (store.clone(), cache.clone());
                let view = if n % 2 == 0 {
                    View::Base
                } else {
                    View::Tree(tree)
                };
                saman::spawn("test-ask", async move { ask(&s, &c, view, i + n).await })
            })
            .collect();
        for a in asked {
            four.push(a.await.unwrap());
        }
        stund::real::sleep(Duration::from_millis(40)).await;
    }
    check(say(&format!("{state}, four at once, both"), four));
}

fn check(slowest: Duration) {
    if slowest > BOUND {
        out(&format!("  over the bound of {BOUND:?}"));
    }
}

/// A project of FILES files, each of PARTS chunks, in a cache of [`VECTORS`].
async fn measure(files: usize, parts: usize) {
    let dir = tempfile::tempdir().unwrap();
    let begun = stund::real::instant();
    let at = dir.path().to_path_buf();
    let (store, cache) = crate::on_class(move |b| {
        let store = CodeStore::open(b, &at.join("code.db")).unwrap();
        let cache = VectorCache::open_writer(b, &at.join("vectors"), FP, "{}").unwrap();
        (Arc::new(store), Arc::new(cache))
    })
    .await;
    let all: Vec<Listed> = (0..files).map(|f| listed(f, parts)).collect();
    let numbers: HashMap<String, usize> = (0..files).map(|f| (path(f), f)).collect();
    let read = hrafn::read_with(move |_, p| {
        let f = numbers.get(p);
        f.map(|f| text(*f, 0, parts).into_bytes())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    });
    refresh(&store, &all, &read, &[&cache]).await.unwrap();
    out(&format!("the first pass took {:?}", begun.elapsed()));
    let tree = store
        .tree_open("w", "/w", "/g", DoorKind::Cli)
        .await
        .unwrap();
    for f in 0..DIFFERS {
        differ(&store, tree, f * (files / DIFFERS), parts).await;
    }
    let mut seed = 1;
    embed_until(&store, &cache, LACKS, &mut seed).await;
    // the rest of the cache is of other projects
    let held = lag(&store, Some(&cache), View::Base).await.unwrap();
    let own = (held.chunks_total - held.chunks_behind) as usize;
    let mut x = 0x5EED_u64;
    for from in (own..VECTORS).step_by(5_000) {
        let rows: Vec<([u8; 32], Vec<f32>)> = (from..(from + 5_000).min(VECTORS))
            .map(|n| {
                let mut key = [0u8; 32];
                for part in key.chunks_mut(8) {
                    part.copy_from_slice(&next(&mut x).to_le_bytes());
                }
                (key, vector(n as u64))
            })
            .collect();
        cache.put(KeyKind::Chunk, DIMS as u32, &rows).await.unwrap();
    }
    out(&format!(
        "{} chunks of a project, {} without a vector, a cache of {} vectors of {DIMS}; made in {:?}",
        held.chunks_total,
        held.chunks_behind,
        own.max(VECTORS),
        begun.elapsed()
    ));
    rows(&store, &cache, tree, "nothing at work").await;

    let (stop, wrote) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let pass = {
        let (store, cache) = (store.clone(), cache.clone());
        let (stop, wrote) = (stop.clone(), wrote.clone());
        saman::spawn("test-pass", async move {
            let keys = missing(&store, &cache, LACKS as u32).await.unwrap();
            for part in keys.chunks(WRITES) {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                for kind in [KeyKind::Chunk, KeyKind::Path] {
                    let rows: Vec<([u8; 32], Vec<f32>)> = part
                        .iter()
                        .filter(|(k, _, _)| *k == kind)
                        .map(|(_, key, _)| (*key, vector(u64::from(key[0]) + 77)))
                        .collect();
                    if !rows.is_empty() {
                        cache.put(kind, DIMS as u32, &rows).await.unwrap();
                        wrote.fetch_add(rows.len() as u64, Ordering::SeqCst);
                    }
                }
                stund::real::sleep(EVERY).await;
            }
        })
    };
    rows(&store, &cache, tree, "a pass writes vectors").await;
    stop.store(true, Ordering::SeqCst);
    pass.await.unwrap();
    out(&format!(
        "the pass wrote {} vectors",
        wrote.load(Ordering::SeqCst)
    ));
}

#[test]
#[ignore = "timing: a question by meaning, a project of 38,000 chunks and 175,000 vectors in the cache"]
fn by_meaning_in_a_project_of_the_size_of_drgnx() {
    saman::entry(|_| saman::Executor::new(6).unwrap().drive(measure(7_600, 5))).unwrap();
}

#[test]
#[ignore = "timing: a question by meaning, a project of 175,000 chunks"]
fn by_meaning_in_a_project_of_175k_chunks() {
    saman::entry(|_| saman::Executor::new(6).unwrap().drive(measure(7_000, 25))).unwrap();
}
