//! The exact search's speed gates (one-engine design §6a): a literal's first hit, its complete set, a regex with and
//! without a literal, an edit made searchable, 16 queries at once, the index's size and its build, on a synthetic tree of
//! the drgnx size (about 4,000 files) and of the Chromium size (about 400,000). Each row is `#[ignore = "timing: …"]`
//! and is a benchmark, not a row of the timing lane (it is not in `test/timing-rust.txt`): it runs only on request, by
//! itself on the pinned island of the desktop (`perf-exclusive.sh`, release; the command is in `docs/develop/runtime.md`),
//! prints its figures, and asserts the budgets below, which are the design's.
//!
//! Every figure is also taken of the scan without the index (what Hrafn did before it), printed beside it. The rows are
//! run when the user says so (they read real time on a pinned machine).
//!
//! test-pattern: timing (E): real time on a synthetic tree; nothing here is a correctness row (`ngram.rs` has those).

use crate::exact::Repo;
use hrafn::exact::{ExactQuery, need, scan, scan_with};
use hrafn::{GitCli, View};
use std::sync::Arc;
use std::time::Duration;

/// The budgets of one tree size (§6a).
struct Budget {
    files: usize,
    first_hit: Duration,
    literal_p95: Duration,
    regex_literal_p95: Duration,
    /// A regex with no literal is a full scan: its budget, or `rg`'s time on the same files when that is shorter.
    regex_scan_p95: Duration,
    edit: Duration,
    build: Duration,
}

const TREE: Budget = Budget {
    files: 4_000,
    first_hit: Duration::from_millis(2),
    literal_p95: Duration::from_millis(10),
    regex_literal_p95: Duration::from_millis(20),
    regex_scan_p95: Duration::from_millis(100),
    edit: Duration::from_millis(5),
    build: Duration::from_secs(10),
};

const CHROMIUM: Budget = Budget {
    files: 400_000,
    first_hit: Duration::from_millis(10),
    literal_p95: Duration::from_millis(100),
    regex_literal_p95: Duration::from_millis(200),
    regex_scan_p95: Duration::from_secs(10),
    edit: Duration::from_millis(5),
    build: Duration::from_secs(600),
};

/// How many parallel agent queries, and how much slower than one the slowest may be.
const PARALLEL: usize = 16;
const PARALLEL_FACTOR: u32 = 2;
/// The index's size against the source's.
const SIZE_FACTOR: f64 = 1.5;
/// How many times a query shape is asked for its percentile.
const ROUNDS: usize = 40;

/// The text of synthetic file F: functions of common words, one name only this file has (`needle_F`).
fn text(f: usize) -> String {
    let mut s = format!("// module {f}\nconst KEY: &str = \"needle_{f}\";\n");
    for i in 0..12 {
        s.push_str(&format!(
            "fn {}_{}_{f}_{i}(input: &str, limit: usize) -> usize {{\n    let mut n = 0;\n    for part in input.split(',') {{ if part.len() > limit {{ n += 1; }} }}\n    n\n}}\n",
            ["parse", "render", "retry", "flush", "resolve", "encode"][(f + i) % 6],
            ["request", "buffer", "socket", "session", "token", "frame"][(f * 3 + i) % 6],
        ));
    }
    s
}

fn q(pattern: &str, regex: bool, limit: usize) -> ExactQuery {
    ExactQuery {
        pattern: pattern.into(),
        regex,
        limit,
        ..ExactQuery::default()
    }
}

fn p95(mut t: Vec<Duration>) -> Duration {
    t.sort();
    t[((t.len() as f64 * 0.95).ceil() as usize).clamp(1, t.len()) - 1]
}

fn say(line: &str) {
    annall::cli_err(line).unwrap();
}

/// A budget that is met or a line saying it was not: every figure of the row is taken and printed, then the row asserts
/// that none was missed (one run reads them all).
fn within(missed: &mut Vec<String>, ok: bool, what: String) {
    if !ok {
        say(&format!("MISSED: {what}"));
        missed.push(what);
    }
}

/// The query as `search/query` asks it: the snapshot and its candidates in one read, then the scan of those; its time
/// and its hit count.
async fn with_index(r: &Repo, query: &ExactQuery) -> (Duration, usize) {
    let began = stund::real::instant();
    let (snap, narrow) = r
        .store
        .snapshot_narrowed(View::Base, need(query))
        .await
        .unwrap();
    let a = scan_with(&snap, &r.root, &GitCli, &|_| true, query, narrow.as_ref()).unwrap();
    (began.elapsed(), a.hits.len())
}

/// The same without the index: every file read.
async fn without_index(r: &Repo, query: &ExactQuery) -> (Duration, usize) {
    let began = stund::real::instant();
    let a = scan(&*r.snap().await, &r.root, &GitCli, &|_| true, query).unwrap();
    (began.elapsed(), a.hits.len())
}

/// ROUNDS asks of the queries QS (each shape in turn), the times of each way and the hits; both ways must agree.
async fn compare(r: &Repo, what: &str, qs: &[ExactQuery]) -> (Duration, Duration) {
    let (mut on, mut off) = (Vec::new(), Vec::new());
    for round in 0..ROUNDS {
        let query = &qs[round % qs.len()];
        let (a, hits_a) = with_index(r, query).await;
        let (b, hits_b) = without_index(r, query).await;
        assert_eq!(hits_a, hits_b, "{what}: {:?}", query.pattern);
        on.push(a);
        off.push(b);
    }
    let (on, off) = (p95(on), p95(off));
    say(&format!(
        "{what}: p95 {on:?} with the index, {off:?} without"
    ));
    (on, off)
}

async fn row(b: &Budget) {
    let built = stund::real::instant();
    let owned: Vec<(String, Vec<u8>)> = (0..b.files)
        .map(|f| (format!("src/d{}/m{f}.rs", f % 200), text(f).into_bytes()))
        .collect();
    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_slice()))
        .collect();
    let source: u64 = owned.iter().map(|(_, t)| t.len() as u64).sum();
    let r = Repo::new(&refs).await;
    let build = built.elapsed();
    say(&format!("{} files built and indexed in {build:?}", b.files));
    let mut missed: Vec<String> = Vec::new();
    within(
        &mut missed,
        build <= b.build,
        format!("build {build:?} over {:?}", b.build),
    );

    // the index is small enough to be worth keeping
    let bytes = r.store.ngram_bytes().await.unwrap();
    say(&format!("index {bytes} bytes of {source} bytes of source"));
    within(
        &mut missed,
        bytes as f64 <= source as f64 * SIZE_FACTOR,
        format!("index {bytes} over {SIZE_FACTOR} times {source}"),
    );

    // a literal's first hit
    let needles: Vec<ExactQuery> = (0..8)
        .map(|k| q(&format!("needle_{}", k * (b.files / 8) + 1), false, 1))
        .collect();
    let (first, _) = compare(&r, "literal, first hit", &needles).await;
    within(
        &mut missed,
        first <= b.first_hit,
        format!("first hit {first:?} over {:?}", b.first_hit),
    );

    // where a first hit's time goes: the snapshot and its candidates in one read, then the scan of the candidates
    let (mut snap_t, mut scan_t, mut cands) = (Vec::new(), Vec::new(), Vec::new());
    for round in 0..ROUNDS {
        let query = &needles[round % needles.len()];
        let began = stund::real::instant();
        let (snap, narrow) = r
            .store
            .snapshot_narrowed(View::Base, need(query))
            .await
            .unwrap();
        snap_t.push(began.elapsed());
        cands.push(match narrow.as_ref() {
            Some(n) => snap.files().filter(|(_, e)| n.admits(e)).count(),
            None => snap.len(),
        });
        let began = stund::real::instant();
        scan_with(&snap, &r.root, &GitCli, &|_| true, query, narrow.as_ref()).unwrap();
        scan_t.push(began.elapsed());
    }
    cands.sort_unstable();
    say(&format!(
        "first hit breakdown: snapshot+candidates p95 {:?}, scan p95 {:?}, candidates median {}",
        p95(snap_t),
        p95(scan_t),
        cands[cands.len() / 2]
    ));

    // its complete set
    let complete: Vec<ExactQuery> = (0..8)
        .map(|k| q(&format!("needle_{}", k * (b.files / 8) + 2), false, 10_000))
        .collect();
    let (lit, _) = compare(&r, "literal, complete", &complete).await;
    within(
        &mut missed,
        lit <= b.literal_p95,
        format!("literal {lit:?} over {:?}", b.literal_p95),
    );

    // a regex with a required literal, and one with none (a full scan)
    let with_lit: Vec<ExactQuery> = (0..8)
        .map(|k| {
            q(
                &format!("needle_{}\\d*\"", k * (b.files / 8) + 3),
                true,
                10_000,
            )
        })
        .collect();
    let (rl, _) = compare(&r, "regex with a literal, complete", &with_lit).await;
    within(
        &mut missed,
        rl <= b.regex_literal_p95,
        format!("regex {rl:?} over {:?}", b.regex_literal_p95),
    );
    let (rs, _) = compare(
        &r,
        "regex with no literal, complete",
        &[q("\\w+_\\d+_\\d+\\(", true, 10_000)],
    )
    .await;
    within(
        &mut missed,
        rs <= b.regex_scan_p95,
        format!("full scan {rs:?} over {:?}", b.regex_scan_p95),
    );

    // an edit is searchable at once: the file written and added, tier 1's pass over the tree (its listing included),
    // then the search finds it
    let mut edits = Vec::new();
    for k in 0..ROUNDS {
        let rel = format!("edit_{k}.txt");
        let body = format!("fresh edit marker_{k}_zq\n");
        eitri::replace_file(&r.root.join(&rel), body.as_bytes()).unwrap();
        crate::gitfx::git(&r.root, &["add", "-f", &rel]);
        let query = q(&format!("marker_{k}_zq"), false, 10);
        let began = stund::real::instant();
        r.index().await;
        let (_, hits) = with_index(&r, &query).await;
        edits.push(began.elapsed());
        assert_eq!(hits, 1, "the edit {k} is found at once");
    }
    let edit = p95(edits);
    say(&format!("an edit searchable: p95 {edit:?}"));
    within(
        &mut missed,
        edit <= b.edit,
        format!("edit {edit:?} over {:?}", b.edit),
    );

    // sixteen agents at once: the slowest is within twice a lone query
    let one = {
        let mut t = Vec::new();
        for _ in 0..ROUNDS {
            t.push(with_index(&r, &complete[0]).await.0);
        }
        p95(t)
    };
    let r = Arc::new(r);
    let mut tasks = Vec::new();
    for i in 0..PARALLEL {
        let (r, query) = (r.clone(), complete[i % complete.len()].clone());
        tasks.push(saman::spawn("speed-query", async move {
            let mut t = Vec::new();
            for _ in 0..ROUNDS {
                t.push(with_index(&r, &query).await.0);
            }
            t
        }));
    }
    let mut all = Vec::new();
    for t in tasks {
        all.extend(t.await.unwrap());
    }
    let many = p95(all);
    say(&format!(
        "{PARALLEL} queries at once: p95 {many:?}, one alone {one:?}"
    ));
    within(
        &mut missed,
        many <= one * PARALLEL_FACTOR,
        format!("{PARALLEL} at once {many:?} over {PARALLEL_FACTOR} times {one:?}"),
    );
    assert!(missed.is_empty(), "budgets missed: {missed:#?}");
}

#[test]
#[ignore = "timing: exact search speed gates on a tree of 4,000 files"]
fn exact_speed_tree() {
    saman::Executor::new(PARALLEL)
        .unwrap()
        .block_on(async { row(&TREE).await });
}

#[test]
#[ignore = "timing: exact search speed gates on a tree of 400,000 files"]
fn exact_speed_chromium() {
    saman::Executor::new(PARALLEL)
        .unwrap()
        .block_on(async { row(&CHROMIUM).await });
}
