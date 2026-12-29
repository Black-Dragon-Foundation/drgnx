//! The shipped eval: the generator over a fixture repository's history, the metrics, and the non-inferiority gate.
//!
//! test-pattern: pure (D): git runs to its exit in a temporary repository, the store thread answers in order, and the
//! metrics and the bootstrap are functions of their inputs (the bootstrap's generator is seeded); no clock, no wait.

use hrafn::eval::{
    EvalRow, Gate, Report, compare, compare_on, generate, judge, read_set, run, write_sets,
};
use hrafn::{Answer, CodeStore, GitCli, Hit, Lag, Query, refresh};
use std::path::Path;

fn git(b: &saman::Blocking, dir: &Path, day: u32, args: &[&str]) {
    let date = format!("2026-01-{day:02}T12:00:00+0000");
    let st = crate::gitfx::out_with(
        b,
        dir,
        args,
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
        Vec::new(),
    )
    .status;
    assert!(st.success(), "git {args:?}");
}

fn put(b: &saman::Blocking, dir: &Path, path: &str, text: &str) {
    let f = dir.join(path);
    eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
    eitri::replace_file(b, &f, text.as_bytes()).unwrap();
}

fn defun(name: &str, body: &str) -> String {
    format!("(defun {name} (arg)\n  \"Docstring of {name}.\"\n  {body})\n\n")
}

/// Commits FILES under SUBJECT on DAY.
fn commit(b: &saman::Blocking, dir: &Path, day: u32, subject: &str, files: &[(&str, String)]) {
    for (p, t) in files {
        put(b, dir, p, t);
    }
    git(b, dir, day, &["add", "-A"]);
    git(b, dir, day, &["commit", "-q", "-m", subject]);
}

/// The fixture's history; the subject of each commit says what the generator must do with it. Under the temp dir's real
/// path: a root with a link in its path is refused (macOS's /var is one).
fn fixture(b2: &saman::Blocking) -> tempfile::TempDir {
    let t =
        tempfile::tempdir_in(eitri::fs::canonicalize(b2, std::env::temp_dir()).unwrap()).unwrap();
    let d = t.path();
    git(b2, d, 1, &["init", "-q"]);
    let timer =
        |a: &str, b: &str| format!("{}{}", defun("timer-fire", a), defun("timer-cancel", b));
    commit(
        b2,
        d,
        1,
        "Add the timer and window files",
        &[
            ("core/timer.el", timer("(ignore arg)", "(ignore arg)")),
            ("core/window.el", defun("window-split", "(split arg 1)")),
            ("core/old.el", defun("old-helper", "(old arg)")),
            (
                "tests/timer-test.el",
                "(ert-deftest timer-fire-empty ()\n  (should (timer-fire nil)))\n".into(),
            ),
        ],
    );
    commit(
        b2,
        d,
        2,
        "Run the timer when its time is due",
        &[("core/timer.el", timer("(run-due arg)", "(ignore arg)"))],
    );
    commit(
        b2,
        d,
        3,
        "Fix timer-fire crash on an empty queue",
        &[("core/timer.el", timer("(run-due arg t)", "(ignore arg)"))],
    );
    commit(
        b2,
        d,
        4,
        "ABC-123: split windows side by side",
        &[("core/window.el", defun("window-split", "(split arg 2)"))],
    );
    commit(
        b2,
        d,
        5,
        "Drop the cancel helper",
        &[("core/timer.el", defun("timer-fire", "(run-due arg t)"))],
    );
    commit(
        b2,
        d,
        6,
        "Tune the old helper for slow disks",
        &[("core/old.el", defun("old-helper", "(old arg 2)"))],
    );
    git(b2, d, 7, &["rm", "-q", "core/old.el"]);
    git(b2, d, 7, &["commit", "-q", "-m", "Remove the retired file"]);
    git(b2, d, 8, &["mv", "core/window.el", "core/win.el"]);
    git(b2, d, 8, &["commit", "-q", "-m", "Rename the window file"]);
    commit(
        b2,
        d,
        9,
        "Shrink the gap between split windows",
        &[("core/win.el", defun("window-split", "(split arg 3)"))],
    );
    commit(
        b2,
        d,
        10,
        "Cover the empty queue case",
        &[(
            "tests/timer-test.el",
            "(ert-deftest timer-fire-empty ()\n  (should (null (timer-fire nil))))\n".into(),
        )],
    );
    commit(
        b2,
        d,
        11,
        "Share one queue between the timer and the window code",
        &[
            ("core/timer.el", defun("timer-fire", "(run-due arg 1)")),
            ("core/win.el", defun("window-split", "(split arg 4)")),
        ],
    );
    t
}

/// A store holding the fixture at HEAD (tier 1 only).
async fn indexed(_b: &saman::Blocking, root: &Path) -> (CodeStore, tempfile::TempDir) {
    let db = tempfile::tempdir().unwrap();
    let store = crate::open_store_on(&db.path().join("code.db"))
        .await
        .unwrap();
    let listed = crate::list_on(root).await;
    let root = root.to_path_buf();
    let read = hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p)));
    refresh(&store, &listed, &read, &[]).await.unwrap();
    (store, db)
}

/// Pattern D. A subject that names an identifier is dropped, a ticket id is stripped from the others, and the queries
/// are the subjects that remain.
#[test]
fn gen_drops_identifier_subjects() {
    saman::entry(|b| {
        // the fixture is made on the test's own thread, before its runtime starts
        let repo = saman::entry(fixture).expect("the test thread takes the token");
        saman::block_on_current(async {
            let (store, _db) = indexed(b, repo.path()).await;
            let rows = generate(repo.path(), std::sync::Arc::new(GitCli), &store)
                .await
                .unwrap();
            let mut queries: Vec<&str> = rows.iter().map(|r| r.query.as_str()).collect();
            queries.sort();
            assert_eq!(
                queries,
                [
                    "Cover the empty queue case",
                    "Run the timer when its time is due",
                    "Share one queue between the timer and the window code",
                    "Shrink the gap between split windows",
                    "split windows side by side",
                ],
                "{rows:#?}"
            );
            assert!(rows.iter().all(|r| !r.query.contains("timer-fire")));
            assert!(rows.iter().all(|r| !r.query.contains("ABC")));
        })
    })
    .unwrap();
}

/// Pattern D. Targets are the forms around the hunks, found again at HEAD by name (a renamed file follows its
/// functions), and a form that is gone drops its commit.
#[test]
fn gen_maps_targets_through_symbols() {
    saman::entry(|b| {
        // the fixture is made on the test's own thread, before its runtime starts
        let repo = saman::entry(fixture).expect("the test thread takes the token");
        saman::block_on_current(async {
            let (store, _db) = indexed(b, repo.path()).await;
            let rows = generate(repo.path(), std::sync::Arc::new(GitCli), &store)
                .await
                .unwrap();
            let row = |q: &str| {
                rows.iter()
                    .find(|r| r.query == q)
                    .unwrap_or_else(|| panic!("{q}: {rows:#?}"))
            };
            let t = |p: &str, s: &str| (p.to_string(), s.to_string());
            assert_eq!(
                row("split windows side by side").targets,
                [t("core/win.el", "window-split")]
            );
            assert_eq!(
                row("Shrink the gap between split windows").targets,
                [t("core/win.el", "window-split")]
            );
            assert_eq!(
                row("Run the timer when its time is due").targets,
                [t("core/timer.el", "timer-fire")]
            );
            assert_eq!(row("Cover the empty queue case").stratum, "tests");
            let both = row("Share one queue between the timer and the window code");
            assert_eq!(both.stratum, "cross-file");
            assert_eq!(both.targets.len(), 2);
            assert_eq!(row("Run the timer when its time is due").stratum, "symbol");
            // the old helper's commits and the cancel helper's removal leave no row
            assert!(
                rows.iter()
                    .all(|r| !r.query.contains("old helper") && !r.query.contains("cancel"))
            );
            // ages count back from HEAD's day; the halves split the rows by commit id
            assert_eq!(row("Run the timer when its time is due").age_days, 9);
            assert!(rows.iter().all(|r| r.half == "dev" || r.half == "test"));
            assert!(rows.iter().all(|r| r.dir == "core" || r.dir == "tests"));
        })
    })
    .unwrap();
}

fn hit(path: &str, symbol: &str) -> Hit {
    Hit {
        path: path.into(),
        line_start: 1,
        line_end: 2,
        symbol: Some(symbol.into()),
        score: 1.0,
        preview: String::new(),
        routes: vec!["keyword"],
        reanchored: false,
        docs: false,
    }
}

fn answer(hits: Vec<Hit>) -> Answer {
    Answer {
        hits,
        lag: Lag::default(),
        model: None,
        notices: Vec::new(),
    }
}

/// Pattern D. Reciprocal rank, nDCG@10 and file-level recall on hand-worked cases, and a bootstrap interval that is
/// the value itself when every row agrees.
#[test]
fn metrics_known_values() {
    let t = |p: &str, s: &str| (p.to_string(), s.to_string());
    let hits = vec![hit("x.el", "x"), hit("y.el", "y"), hit("a.el", "f")];
    let j = judge(&[t("a.el", "f")], &hits);
    assert!((j.rr - 1.0 / 3.0).abs() < 1e-12);
    assert!((j.ndcg - 0.5).abs() < 1e-12, "1 / log2(3 + 1)");
    assert!(j.file_at5 == 1.0 && j.file_at10 == 1.0);
    // two targets in two files: one at rank 1, one at rank 7
    let mut hits: Vec<Hit> = (0..6).map(|i| hit("z.el", &format!("z{i}"))).collect();
    hits.insert(0, hit("a.el", "f"));
    hits.push(hit("b.el", "g"));
    let j = judge(&[t("a.el", "f"), t("b.el", "g")], &hits);
    assert_eq!(j.rr, 1.0);
    assert!((j.file_at5 - 0.5).abs() < 1e-12 && j.file_at10 == 1.0);
    let ideal = 1.0 + 1.0 / 3f64.log2();
    let got = 1.0 + 1.0 / 9f64.log2();
    assert!((j.ndcg - got / ideal).abs() < 1e-12);
    // a miss, and a target past rank 10
    let hits: Vec<Hit> = (0..12).map(|i| hit("z.el", &format!("z{i}"))).collect();
    let j = judge(&[t("a.el", "f")], &hits);
    assert_eq!(
        (j.rr, j.ndcg, j.file_at5, j.file_at10),
        (0.0, 0.0, 0.0, 0.0)
    );
    // a target with no symbol is any chunk of its file
    let j = judge(&[t("cfg.toml", "")], &[hit("cfg.toml", "x")]);
    assert_eq!(j.rr, 1.0);

    let rows = rows_of(&[("symbol", 50)]);
    let r = run(&rows, &|_q: &Query| answer(vec![hit("a.el", "f")]));
    let s = &r.strata["symbol"];
    assert_eq!((s.mrr, s.mrr_ci), (1.0, (1.0, 1.0)));
    assert_eq!(r.overall.n, 50);
}

/// Pattern D. File MRR@10: the reciprocal rank of the first hit in any target file, whatever its symbol (a chunker that
/// gives no symbol still scores), and its summary.
#[test]
fn file_mrr_counts_the_first_hit_in_a_target_file() {
    let t = |p: &str, s: &str| (p.to_string(), s.to_string());
    let plain = |p: &str| Hit {
        symbol: None,
        ..hit(p, "")
    };
    let hits = vec![plain("x.el"), plain("y.el"), plain("a.el")];
    let j = judge(&[t("a.el", "f")], &hits);
    assert_eq!(j.rr, 0.0, "no symbol: no chunk-level hit");
    assert!((j.file_rr.unwrap() - 1.0 / 3.0).abs() < 1e-12);
    let hits: Vec<Hit> = (0..12).map(|i| hit("z.el", &format!("z{i}"))).collect();
    assert_eq!(judge(&[t("a.el", "f")], &hits).file_rr, Some(0.0));
    let mut hits: Vec<Hit> = (0..10).map(|i| hit("z.el", &format!("z{i}"))).collect();
    hits.push(hit("a.el", "f"));
    assert_eq!(
        judge(&[t("a.el", "f")], &hits).file_rr,
        Some(0.0),
        "rank 11"
    );

    let rows = rows_of(&[("symbol", 20)]);
    let r = run(&rows, &|_q: &Query| {
        answer(vec![plain("z.el"), plain("a.el")])
    });
    assert_eq!((r.overall.mrr, r.overall.file_mrr), (0.0, 0.5));
}

/// Pattern D. The gate on file MRR: the same floors over the paired file-level difference; a report made before file
/// MRR existed (no `file_rr`) is refused rather than read as zeros.
#[test]
fn compare_on_file_mrr() {
    let rows = rows_of(&[("symbol", 400)]);
    let base = report(&rows, &[]);
    // B finds the file at rank 1 with no symbols: chunk MRR falls to 0, file MRR holds
    let cand = run(&rows, &|_q: &Query| {
        answer(vec![Hit {
            symbol: None,
            ..hit("a.el", "")
        }])
    });
    assert!(!compare_on(&base, &cand, Gate::Chunk).unwrap().pass);
    assert!(!compare_on(&base, &cand, Gate::Floor).unwrap().pass);
    let v = compare_on(&base, &cand, Gate::File).unwrap();
    assert!(v.pass, "{v:?}");
    assert_eq!(v.overall.mean, 0.0);
    let mut old = base.clone();
    for r in old.rows.values_mut() {
        r.judged.file_rr = None;
    }
    assert!(compare_on(&old, &cand, Gate::File).is_err());
    assert!(compare_on(&old, &cand, Gate::Chunk).is_ok());
}

fn rows_of(strata: &[(&str, usize)]) -> Vec<EvalRow> {
    let mut rows = Vec::new();
    for (s, n) in strata {
        for i in 0..*n {
            rows.push(EvalRow {
                id: format!("{s}-{i:03}"),
                stratum: (*s).into(),
                query: format!("{s}-{i:03}"),
                targets: vec![("a.el".into(), "f".into())],
                age_days: 1,
                dir: ".".into(),
                half: "dev".into(),
            });
        }
    }
    rows
}

/// A run in which the rows named in WORSE find their target at rank 2, and all others at rank 1.
fn report(rows: &[EvalRow], worse: &[&str]) -> Report {
    run(rows, &|q: &Query| {
        if worse.contains(&q.text.as_str()) {
            answer(vec![hit("b.el", "g"), hit("a.el", "f")])
        } else {
            answer(vec![hit("a.el", "f")])
        }
    })
}

/// Pattern D. The gate: the lower bound of the paired MRR@10 difference must stay above -0.01 overall and -0.03 in
/// each stratum of 30 rows or more (a smaller one is reported, not gated); two reports over different rows are refused.
#[test]
fn compare_noninferiority_rule() {
    let rows = rows_of(&[("symbol", 400), ("docs", 30), ("config", 29)]);
    let base = report(&rows, &[]);
    // the same: passes, difference exactly 0
    let v = compare(&base, &report(&rows, &[])).unwrap();
    assert!(v.pass, "{v:?}");
    assert_eq!(v.overall.mean, 0.0);
    // one row of 459 slips a rank: inside both bounds
    let v = compare(&base, &report(&rows, &["symbol-000"])).unwrap();
    assert!(v.pass, "{v:?}");
    assert!(v.overall.mean < 0.0 && v.overall.lo > -0.01);
    // one row of the 30-row stratum slips: overall is fine, the stratum's bound is not
    let v = compare(&base, &report(&rows, &["docs-000"])).unwrap();
    assert!(!v.pass, "{v:?}");
    assert!(v.overall.lo > -0.01, "{v:?}");
    assert!(v.reasons.iter().any(|r| r.contains("docs")), "{v:?}");
    // one row of the 29-row stratum slips: its bound is as low, but it is reported, not gated
    let v = compare(&base, &report(&rows, &["config-000"])).unwrap();
    assert!(v.pass, "{v:?}");
    assert!(v.strata["config"].lo < -0.03, "{v:?}");
    // everything slips: overall fails
    let all: Vec<String> = rows.iter().map(|r| r.query.clone()).collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let v = compare(&base, &report(&rows, &all)).unwrap();
    assert!(
        !v.pass && v.reasons.iter().any(|r| r.contains("overall")),
        "{v:?}"
    );
    // different queries: refused
    let other = rows_of(&[("symbol", 399), ("docs", 20)]);
    assert!(compare(&base, &report(&other, &[])).is_err());
}

/// Pattern D. The restated gate (hrafn-agent-tools Task 4, 2026-11-10): the chunk difference is at least 0, the file
/// difference's upper bound is at least 0, and the strata are reported but do not gate.
#[test]
fn the_restated_gate() {
    let rows = rows_of(&[("symbol", 400), ("docs", 30)]);
    let base = report(&rows, &[]);
    let plain = |p: &str| Hit {
        symbol: None,
        ..hit(p, "")
    };
    // chunk: no worse passes, a slip fails (no interval: the point difference)
    assert!(
        compare_on(&base, &report(&rows, &[]), Gate::Chunk)
            .unwrap()
            .pass
    );
    let slip = compare_on(&base, &report(&rows, &["symbol-000"]), Gate::Chunk).unwrap();
    assert!(
        !slip.pass && slip.reasons[0].contains("below 0"),
        "{slip:?}"
    );
    // file: a candidate that finds the file one place lower on one row of 430 is inside its interval: passes by the upper bound
    let few: Vec<String> = rows.iter().take(1).map(|r| r.query.clone()).collect();
    let cand = run(&rows, &|q: &Query| {
        if few.contains(&q.text) {
            answer(vec![plain("b.el"), plain("a.el")])
        } else {
            answer(vec![plain("a.el")])
        }
    });
    let v = compare_on(&base, &cand, Gate::File).unwrap();
    assert!(
        v.pass && v.overall.mean < 0.0 && v.overall.hi >= 0.0,
        "{v:?}"
    );
    // everything one place lower: the upper bound is below 0
    let cand = run(&rows, &|_q: &Query| {
        answer(vec![plain("b.el"), plain("a.el")])
    });
    let v = compare_on(&base, &cand, Gate::File).unwrap();
    assert!(
        !v.pass && v.reasons.iter().any(|r| r.contains("upper bound")),
        "{v:?}"
    );
    // strata are reported, never gating: the base finds 60 rows one place lower, the candidate fixes them and loses a whole
    // 30-row stratum: the overall difference is a gain, the stratum's interval is below 0, and the gate passes
    let slow: Vec<String> = rows
        .iter()
        .filter(|r| r.stratum == "symbol")
        .take(60)
        .map(|r| r.query.clone())
        .collect();
    let docs: Vec<String> = rows
        .iter()
        .filter(|r| r.stratum == "docs")
        .map(|r| r.query.clone())
        .collect();
    let base = run(&rows, &|q: &Query| {
        if slow.contains(&q.text) {
            answer(vec![plain("b.el"), plain("a.el")])
        } else {
            answer(vec![plain("a.el")])
        }
    });
    let cand = run(&rows, &|q: &Query| {
        if docs.contains(&q.text) {
            answer(vec![plain("b.el"), plain("a.el")])
        } else {
            answer(vec![plain("a.el")])
        }
    });
    let v = compare_on(&base, &cand, Gate::File).unwrap();
    assert!(
        v.pass && v.overall.mean > 0.0 && v.strata["docs"].hi < 0.0,
        "{v:?}"
    );
}

/// Pattern D. A candidate with a coverage failure, or an exact-symbol recall below 1.0, fails whatever its ranks.
#[test]
fn coverage_failure_fails_gate() {
    let rows = rows_of(&[("symbol", 50)]);
    let base = report(&rows, &[]);
    let mut cand = report(&rows, &[]);
    assert!(compare(&base, &cand).unwrap().pass);
    cand.coverage_errors = vec!["file without chunks: x.el".into()];
    let v = compare(&base, &cand).unwrap();
    assert!(
        !v.pass && v.reasons.iter().any(|r| r.contains("coverage")),
        "{v:?}"
    );
    cand.coverage_errors.clear();
    cand.exact_symbol_r1 = Some(0.98);
    let v = compare(&base, &cand).unwrap();
    assert!(
        !v.pass && v.reasons.iter().any(|r| r.contains("exact")),
        "{v:?}"
    );
    cand.exact_symbol_r1 = Some(1.0);
    assert!(compare(&base, &cand).unwrap().pass);
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(p, s)| (p.to_string(), s.to_string()))
        .collect()
}

/// Pattern D. The map yield on hand-made maps: the share of target definitions shown, and of target files.
#[test]
fn map_yield_on_hand_made_maps() {
    use hrafn::eval::map_yield;
    let targets = pairs(&[("a.rs", "f"), ("a.rs", "g"), ("b.rs", "h")]);
    let shown = pairs(&[("a.rs", "f"), ("b.rs", "h"), ("c.rs", "f"), ("a.rs", "x")]);
    let y = map_yield(&targets, &shown);
    assert!((y.def.unwrap() - 2.0 / 3.0).abs() < 1e-9, "{y:?}");
    assert_eq!(y.file, 1.0);
    let y = map_yield(&targets, &pairs(&[("a.rs", "x")]));
    assert_eq!(
        (y.def, y.file),
        (Some(0.0), 0.5),
        "a file shown without its target definition"
    );
    // a target that names no symbol (any chunk of the file) counts for files only
    let y = map_yield(
        &pairs(&[("docs/a.md", "")]),
        &pairs(&[("docs/a.md", "Intro")]),
    );
    assert_eq!((y.def, y.file), (None, 1.0));
}

/// Pattern D. The search baseline packs hits in rank order, each with its header line, until the next would pass the
/// budget's estimate (characters ÷ 4).
#[test]
fn search_hits_pack_until_the_budget() {
    use hrafn::eval::pack;
    let hits = vec![hit("a.rs", "f"), hit("b.rs", "g"), hit("c.rs", "h")];
    // "a.rs:1-2\n" is 9 characters; each chunk is 391: 400 characters, 100 tokens a hit
    let chars = |_: &Hit| 391;
    assert_eq!(
        pack(&hits, 250, &chars),
        pairs(&[("a.rs", "f"), ("b.rs", "g")])
    );
    assert_eq!(pack(&hits, 300, &chars).len(), 3);
    assert!(pack(&hits, 99, &chars).is_empty());
}

/// Pattern D. Yields summarised per stratum and overall, def-yield over the rows that have one.
#[test]
fn yields_summarise_per_stratum() {
    use hrafn::eval::{MapYield, summarize_yield};
    let rows = vec![
        (
            "symbol".to_string(),
            MapYield {
                def: Some(1.0),
                file: 1.0,
            },
        ),
        (
            "symbol".to_string(),
            MapYield {
                def: Some(0.0),
                file: 0.5,
            },
        ),
        (
            "docs".to_string(),
            MapYield {
                def: None,
                file: 0.0,
            },
        ),
    ];
    let s = summarize_yield(&rows);
    assert_eq!((s["all"].n, s["all"].def_n), (3, 2));
    assert!(
        (s["all"].def - 0.5).abs() < 1e-9 && (s["all"].file - 0.5).abs() < 1e-9,
        "{s:?}"
    );
    assert_eq!(s["symbol"].file, 0.75);
    assert_eq!((s["docs"].def_n, s["docs"].def), (0, 0.0));
}

fn row(id: &str, half: &str) -> EvalRow {
    EvalRow {
        id: id.into(),
        stratum: "symbol".into(),
        query: format!("find {id}"),
        targets: vec![("a.rs".into(), "a".into())],
        age_days: 1,
        dir: "src".into(),
        half: half.into(),
    }
}

/// The frozen sets are written once, one file a half, and a second write refuses and leaves them as they were.
#[test]
fn the_sets_are_written_once_and_never_overwritten() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let rows = vec![row("a1", "dev"), row("b2", "test"), row("c3", "dev")];
        write_sets(b, dir.path(), &rows).unwrap();
        assert_eq!(
            read_set(b, &dir.path().join("dev.jsonl")).unwrap(),
            [rows[0].clone(), rows[2].clone()]
        );
        assert_eq!(
            read_set(b, &dir.path().join("test.jsonl")).unwrap(),
            [rows[1].clone()]
        );
        let e = write_sets(b, dir.path(), &[row("z9", "dev")]).unwrap_err();
        assert!(e.to_string().contains("frozen"), "{e}");
        assert_eq!(
            read_set(b, &dir.path().join("dev.jsonl")).unwrap(),
            [rows[0].clone(), rows[2].clone()]
        );
    })
    .unwrap();
}
