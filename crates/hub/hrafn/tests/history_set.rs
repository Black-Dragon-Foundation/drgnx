//! The history eval's set and scores (`hrafn::eval::history`, Task 27f): every question of `eval/drgnx/history.jsonl`
//! names commits this checkout has, with their subjects as git has them, and a run is scored as recall at 5.
//!
//! test-pattern: pure (D): git runs to its exit in the checkout (read only), and the scores are functions of their
//! inputs; no clock, no wait.

use hrafn::eval::history::{HISTORY_K, HistoryQuestion, KINDS, passes, read_history, score};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The checkout this crate is built from.
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn set(b: &saman::Blocking) -> Vec<HistoryQuestion> {
    read_history(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/drgnx/history.jsonl"),
    )
    .unwrap()
}

/// The set's shape (the manager's review of 27f): at least 30 questions, about a third answered only by a body or a
/// diff, three series; each sha a commit HEAD reaches, whose subject is the one written down.
#[test]
fn the_history_set_names_real_commits_with_their_subjects() {
    saman::entry(|b| {
        let set = set(b);
        assert!(set.len() >= 30, "{} questions", set.len());
        let ids: BTreeSet<&str> = set.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids.len(), set.len(), "the ids are unique");
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for q in &set {
            assert!(
                KINDS.contains(&q.kind.as_str()),
                "{}: kind {}",
                q.id,
                q.kind
            );
            *kinds.entry(q.kind.as_str()).or_default() += 1;
            assert!(
                (1..=q.shas.len()).contains(&q.need),
                "{}: need {} of {}",
                q.id,
                q.need,
                q.shas.len()
            );
            assert_eq!(
                q.subjects.len(),
                q.shas.len(),
                "{}: a subject per sha",
                q.id
            );
            if q.kind == "series" {
                assert!(
                    q.need >= 2 && q.shas.len() > q.need,
                    "{}: a series lists more than it needs",
                    q.id
                );
            }
        }
        let deep =
            kinds.get("body").copied().unwrap_or(0) + kinds.get("diff").copied().unwrap_or(0);
        assert!(deep >= 10, "body and diff questions: {kinds:?}");
        assert!(kinds.get("series").copied().unwrap_or(0) >= 3, "{kinds:?}");
        let repo = checkout();
        for q in &set {
            for (sha, subject) in q.shas.iter().zip(&q.subjects) {
                let o = crate::gitfx::out(b, &repo, &["log", "-1", "--format=%s", sha, "--"]);
                assert!(
                    o.status.success(),
                    "{}: no commit {sha}: {}",
                    q.id,
                    o.stderr_text().trim()
                );
                assert_eq!(
                    String::from_utf8_lossy(&o.stdout).trim(),
                    subject,
                    "{}: {sha}'s subject",
                    q.id
                );
                let reached =
                    crate::gitfx::out(b, &repo, &["merge-base", "--is-ancestor", sha, "HEAD"]);
                assert!(
                    reached.status.success(),
                    "{}: HEAD does not reach {sha}",
                    q.id
                );
            }
        }
    })
    .unwrap();
}

fn question(kind: &str, shas: &[&str], need: usize) -> HistoryQuestion {
    HistoryQuestion {
        id: format!("{kind}-{}", shas.join("-")),
        kind: kind.into(),
        query: "q".into(),
        shas: shas.iter().map(|s| (*s).to_string()).collect(),
        need,
        subjects: shas.iter().map(|_| "s".to_string()).collect(),
    }
}

fn answer(shas: &[&str]) -> Vec<String> {
    shas.iter()
        .map(|s| format!("{s}0123456789abcdef"))
        .collect()
}

/// A short sha matches a full one by prefix; only the first five count; a series needs its NEED of them.
#[test]
fn a_question_passes_when_its_need_of_shas_are_in_the_top_five() {
    assert_eq!(HISTORY_K, 5);
    let one = question("subject", &["aaa1"], 1);
    assert!(passes(&one, &answer(&["bbb2", "aaa1"])));
    assert!(
        !passes(&one, &answer(&["b1", "b2", "b3", "b4", "b5", "aaa1"])),
        "past the fifth"
    );
    assert!(!passes(&one, &[]));
    let series = question("series", &["c1", "c2", "c3"], 2);
    assert!(
        !passes(&series, &answer(&["c1", "x1"])),
        "one of the two it needs"
    );
    assert!(passes(&series, &answer(&["c3", "x1", "c1"])));
    assert!(
        !passes(&one, &["aaa".to_string()]),
        "a shorter answer sha is no match"
    );
}

/// Recall per kind and overall, and the ids that missed (a question nobody answered is a miss).
#[test]
fn recall_is_reported_per_kind_with_the_misses() {
    let qs = vec![
        question("subject", &["a1"], 1),
        question("subject", &["a2"], 1),
        question("body", &["b1"], 1),
        question("series", &["s1", "s2", "s3"], 2),
    ];
    let mut answers = BTreeMap::new();
    answers.insert(qs[0].id.clone(), answer(&["a1"]));
    answers.insert(qs[1].id.clone(), answer(&["zz"]));
    answers.insert(qs[3].id.clone(), answer(&["s2", "s3"]));
    let r = score(&qs, &answers);
    assert_eq!(r.kinds["subject"], (1, 2));
    assert_eq!(r.kinds["body"], (0, 1));
    assert_eq!(r.kinds["series"], (1, 1));
    assert_eq!(r.misses, vec![qs[1].id.clone(), qs[2].id.clone()]);
    assert!((r.recall() - 0.5).abs() < 1e-9, "{}", r.recall());
}
