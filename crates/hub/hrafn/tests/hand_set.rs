//! The hand-written eval set (`hrafn::eval::hand`, one-engine design §3 Layer 3, item 7): 50 questions over drgnx's own
//! code, frozen, that a change to chunking, the model, centring, fusion or the reranker is gated on beside the history
//! questions. The real run (the model, the GPU) is the user's to start: `ratatoskr search eval run --set hand`.
//!
//! test-pattern: pure (D): the set is data; the runner is given the answers a person would call perfect and none.

use hrafn::Lag;
use hrafn::eval::{self, EvalRow, hand};
use hrafn::query::{Answer, Hit};
use std::collections::BTreeSet;
use std::path::Path;

fn rows() -> Vec<EvalRow> {
    hand::questions().unwrap()
}

/// The workspace's root (the tree the questions are about).
fn tree() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

/// The set is 50 distinct questions in one stratum, and each answer is a file of the tree: a moved or deleted file fails
/// here, and its question is replaced by a new id (a frozen set is never edited in place).
#[test]
fn the_hand_set_is_fifty_questions_whose_answers_are_files_of_the_tree() {
    saman::entry(|b| {
        let rows = rows();
        assert_eq!(rows.len(), hand::COUNT);
        let ids: BTreeSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), hand::COUNT, "every id once");
        let queries: BTreeSet<&str> = rows.iter().map(|r| r.query.as_str()).collect();
        assert_eq!(queries.len(), hand::COUNT, "every question once");
        // every missing file in one failure: a move of a folder takes the answers of several questions along
        let mut missing = Vec::new();
        for r in &rows {
            assert_eq!(r.stratum, hand::STRATUM, "{}", r.id);
            assert_eq!(r.targets.len(), 1, "{}", r.id);
            let path = &r.targets[0].0;
            if !eitri::fs::is_file(b, tree().join(path)) {
                missing.push(format!("{}: no file {path}", r.id));
            }
            assert!(!r.query.trim().is_empty(), "{}", r.id);
        }
        assert!(missing.is_empty(), "{}", missing.join("\n"));
        assert_eq!(
            rows.iter().filter(|r| r.half == "dev").count(),
            hand::COUNT / 2
        );
    })
    .unwrap();
}

/// A question that names its answer's file, or a path, tests nothing: it is found by a literal.
#[test]
fn no_question_names_its_answer() {
    for r in rows() {
        let file = r.targets[0].0.rsplit('/').next().unwrap();
        assert!(!r.query.contains(file), "{}: names {file}", r.id);
        assert!(!r.query.contains('/'), "{}: holds a path", r.id);
    }
}

fn hit(path: &str) -> Hit {
    Hit {
        path: path.to_string(),
        line_start: 1,
        line_end: 2,
        symbol: None,
        score: 1.0,
        preview: String::new(),
        routes: vec!["vector"],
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

/// The runner scores the set as the history sets are scored: every question answered with its file first has chunk MRR
/// 1 and file recall@5 1; none answered has 0 of both, in the one stratum the gate floors.
#[test]
fn the_runner_scores_the_set_as_a_set() {
    let rows = rows();
    let by_query = |q: &str| rows.iter().find(|r| r.query == q).unwrap();
    let perfect = eval::run(&rows, &|q| {
        answer(vec![hit(&by_query(&q.text).targets[0].0)])
    });
    assert_eq!(perfect.overall.n, hand::COUNT);
    assert!(
        (perfect.overall.mrr - 1.0).abs() < 1e-9,
        "{:?}",
        perfect.overall
    );
    assert!((perfect.overall.recall5 - 1.0).abs() < 1e-9);
    assert_eq!(perfect.strata.keys().collect::<Vec<_>>(), [hand::STRATUM]);
    let none = eval::run(&rows, &|_| answer(Vec::new()));
    assert_eq!(none.overall.mrr, 0.0);
    assert_eq!(none.overall.recall5, 0.0);
    // a run that is worse is refused by the gate: the set is big enough for its stratum to gate
    let verdict = eval::compare(&perfect, &none).unwrap();
    assert!(!verdict.pass, "{verdict:?}");
    assert!(
        verdict.strata.contains_key(hand::STRATUM),
        "the stratum has {} rows, at least {}",
        hand::COUNT,
        eval::GATED_STRATUM_ROWS
    );
}
