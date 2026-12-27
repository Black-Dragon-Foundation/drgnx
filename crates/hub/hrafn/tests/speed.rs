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
use hrafn::View;
use hrafn::exact::{ExactQuery, need};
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
    let a = crate::scan_on(&snap, &r.root, |_, _| true, query, narrow.as_ref())
        .await
        .unwrap();
    (began.elapsed(), a.hits.len())
}

/// The same without the index: every file read.
async fn without_index(r: &Repo, query: &ExactQuery) -> (Duration, usize) {
    let began = stund::real::instant();
    let a = crate::scan_on(&r.snap().await, &r.root, |_, _| true, query, None)
        .await
        .unwrap();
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

/// The grams a need reads, in the order the index's evaluation reads them (`ngram/seg.rs` `eval`).
fn grams_of(n: &hrafn::ngram::Need, out: &mut Vec<u32>) {
    use hrafn::ngram::Need;
    match n {
        Need::Any => {}
        Need::All(g) => out.extend(g),
        Need::And(p) | Need::Or(p) => p.iter().for_each(|x| grams_of(x, out)),
        Need::Folded(i) => grams_of(i, out),
    }
}

fn varints(bytes: &[u8]) -> Vec<i64> {
    let (mut out, mut v, mut shift, mut prev) = (Vec::new(), 0u64, 0u32, 0i64);
    for b in bytes {
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 != 0 {
            shift += 7;
        } else {
            prev += v as i64;
            out.push(prev);
            (v, shift) = (0, 0);
        }
    }
    out
}

/// Measure only: the first hit's time inside the index's candidate lookup (`seg::candidates`) and the scan's. The
/// lookup is repeated here step by step on the same tables, each step timed, so nothing of the product changes.
async fn profile_first_hit(r: &Repo, queries: &[ExactQuery]) {
    use std::collections::BTreeSet;
    // the snapshot: the kept one (what every query after the first takes)
    let mut snap_t = Vec::new();
    for _ in 0..ROUNDS {
        let began = stund::real::instant();
        let kept = r.store.snapshot(View::Base).await.unwrap();
        drop(kept);
        snap_t.push(began.elapsed());
    }
    say(&format!(
        "profile: snapshot taken (kept) p95 {:?}",
        p95(snap_t)
    ));
    let snap = r.store.snapshot(View::Base).await.unwrap();
    for query in queries.iter().take(2) {
        let n = need(query);
        let mut grams = Vec::new();
        grams_of(&n, &mut grams);
        say(&format!(
            "profile: need of {:?} is {} grams in order {:?}; shape {:?}",
            query.pattern,
            grams.len(),
            grams,
            std::mem::discriminant(&n)
        ));
        let g2 = grams.clone();
        let lines: Vec<String> = r
            .store
            .handle()
            .read(move |c| {
                let mut out = Vec::new();
                let t = stund::real::instant();
                let segs: Vec<i64> = c
                    .prepare("select id from ngram_seg")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                out.push(format!("segments: {} listed in {:?}", segs.len(), t.elapsed()));
                let states: Vec<(String, i64)> = c
                    .prepare("select state, count(*) from ngram_seg group by state order by state")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                out.push(format!("segments by state (state, count): {states:?}"));
                let mut get = c.prepare("select ids from ngram_post where seg = ?1 and gram = ?2")?;
                let mut acc: Option<BTreeSet<i64>> = None;
                let (mut t_sql, mut t_dec, mut t_set, mut t_and) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
                let (mut calls, mut rows_n, mut bytes_n, mut ids_n) = (0u64, 0u64, 0u64, 0u64);
                for g in &g2 {
                    let (mut g_ids, mut g_rows, mut g_bytes) = (0u64, 0u64, 0u64);
                    let tg = stund::real::instant();
                    let mut holders = BTreeSet::new();
                    for seg in &segs {
                        let t = stund::real::instant();
                        calls += 1;
                        let mut rows = get.query(rusqlite::params![seg, i64::from(*g)])?;
                        let mut raw: Vec<Vec<u8>> = Vec::new();
                        while let Some(row) = rows.next()? {
                            raw.push(row.get::<_, Vec<u8>>(0)?);
                        }
                        t_sql += t.elapsed();
                        for bytes in raw {
                            g_rows += 1;
                            g_bytes += bytes.len() as u64;
                            let t = stund::real::instant();
                            let ids = varints(&bytes);
                            t_dec += t.elapsed();
                            g_ids += ids.len() as u64;
                            let t = stund::real::instant();
                            holders.extend(ids);
                            t_set += t.elapsed();
                        }
                    }
                    rows_n += g_rows;
                    bytes_n += g_bytes;
                    ids_n += g_ids;
                    let t = stund::real::instant();
                    acc = Some(match acc.take() {
                        None => holders,
                        Some(a) => a.intersection(&holders).copied().collect(),
                    });
                    t_and += t.elapsed();
                    out.push(format!(
                        "gram {g:#010x}: {g_rows} rows, {g_bytes} bytes, {g_ids} ids, {:?}; running intersection {}",
                        tg.elapsed(),
                        acc.as_ref().map_or(0, BTreeSet::len)
                    ));
                    if acc.as_ref().is_some_and(BTreeSet::is_empty) {
                        break;
                    }
                }
                out.push(format!(
                    "postings: {calls} lookups, {rows_n} rows, {bytes_n} bytes, {ids_n} ids; sql {t_sql:?}, decode {t_dec:?}, set inserts {t_set:?}, intersections {t_and:?}"
                ));
                let t = stund::real::instant();
                let total: i64 = c.query_row("select count(*) from ngram_blob", [], |r| r.get(0))?;
                out.push(format!("count(*) of ngram_blob = {total}: {:?}", t.elapsed()));
                let ids = acc.unwrap_or_default();
                let t = stund::real::instant();
                let mut name = c.prepare("select blob from ngram_blob where id = ?1")?;
                for id in &ids {
                    let _: String = name.query_row([id], |r| r.get(0))?;
                }
                out.push(format!("{} names looked up: {:?}", ids.len(), t.elapsed()));
                Ok(out)
            })
            .await
            .unwrap();
        for l in lines {
            say(&format!("profile: {l}"));
        }
        // the scan's parts, taken apart: the walk of the snapshot's files, the reads of the candidates, the whole scan
        let (snap_c, narrow) = r
            .store
            .snapshot_narrowed(View::Base, need(query))
            .await
            .unwrap();
        let narrow = narrow.expect("a literal narrows");
        let t = stund::real::instant();
        let paths: Vec<String> = snap_c
            .files()
            .filter(|(_, e)| narrow.admits(e))
            .map(|(p, _)| p.to_string())
            .collect();
        say(&format!(
            "profile: walk of the snapshot's {} files for the {} admitted: {:?}",
            snap.len(),
            paths.len(),
            t.elapsed()
        ));
        let t = stund::real::instant();
        let mut bytes = 0usize;
        for p in &paths {
            bytes += eitri::fs::read_async(r.root.join(p))
                .await
                .map_or(0, |b| b.len());
        }
        say(&format!(
            "profile: {} candidate files read ({bytes} bytes): {:?}",
            paths.len(),
            t.elapsed()
        ));
        let mut whole = Vec::new();
        for _ in 0..ROUNDS {
            let t = stund::real::instant();
            crate::scan_on(&snap_c, &r.root, |_, _| true, query, Some(&narrow))
                .await
                .unwrap();
            whole.push(t.elapsed());
        }
        say(&format!("profile: scan_with of them p95 {:?}", p95(whole)));
    }
}

async fn row(b2: &saman::Blocking, b: &Budget) {
    let built = stund::real::instant();
    let owned: Vec<(String, Vec<u8>)> = (0..b.files)
        .map(|f| (format!("src/d{}/m{f}.rs", f % 200), text(f).into_bytes()))
        .collect();
    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_slice()))
        .collect();
    let source: u64 = owned.iter().map(|(_, t)| t.len() as u64).sum();
    let r = Repo::new(b2, &refs).await;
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
        crate::scan_on(&snap, &r.root, |_, _| true, query, narrow.as_ref())
            .await
            .unwrap();
        scan_t.push(began.elapsed());
    }
    cands.sort_unstable();
    say(&format!(
        "first hit breakdown: snapshot+candidates p95 {:?}, scan p95 {:?}, candidates median {}",
        p95(snap_t),
        p95(scan_t),
        cands[cands.len() / 2]
    ));

    profile_first_hit(&r, &needles).await;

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
        eitri::replace_file_async(&r.root.join(&rel), body.as_bytes())
            .await
            .unwrap();
        crate::gitfx::git(b2, &r.root, &["add", "-f", &rel]);
        let query = q(&format!("marker_{k}_zq"), false, 10);
        let began = stund::real::instant();
        r.index(b2).await;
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
    saman::entry(|b| {
        saman::Executor::new(PARALLEL)
            .unwrap()
            .block_on(async { row(b, &TREE).await });
    })
    .unwrap();
}

#[test]
#[ignore = "timing: exact search speed gates on a tree of 400,000 files"]
fn exact_speed_chromium() {
    saman::entry(|b| {
        saman::Executor::new(PARALLEL)
            .unwrap()
            .block_on(async { row(b, &CHROMIUM).await });
    })
    .unwrap();
}
