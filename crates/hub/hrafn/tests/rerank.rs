//! The reranker's model-free part (`hrafn::rerank`, one-engine design §3 Layer 3, item 4): reordering the top of an
//! answer by a reranker's scores, and the install's proof that a reranker's scores tell an answer from a non-answer. The
//! model is a stand-in that scores by words shared with the question; the real one (Qwen3-Reranker-0.6B on the engine)
//! is the hub's.
//!
//! test-pattern: pure (D): a reranker is a function of its inputs.

use hrafn::Lag;
use hrafn::query::{Answer, Hit};
use hrafn::rerank::{
    BoxFuture, CHECK_DOCS, Refused, RerankError, Reranker, TOP, apply, check_installable,
};

/// Scores a document by how many of the question's words it holds.
struct Overlap;

impl Reranker for Overlap {
    fn score<'a>(
        &'a self,
        query: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async move {
            let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
            Ok(docs
                .iter()
                .map(|d| {
                    let d = d.to_lowercase();
                    words.iter().filter(|w| d.contains(w.as_str())).count() as f32
                })
                .collect())
        })
    }
}

/// Every pair the same: a model file without its rerank template.
struct Flat;

impl Reranker for Flat {
    fn score<'a>(
        &'a self,
        _: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async move { Ok(vec![0.0001; docs.len()]) })
    }
}

/// The last document first.
struct Backwards;

impl Reranker for Backwards {
    fn score<'a>(
        &'a self,
        _: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async move { Ok((0..docs.len()).map(|i| i as f32).collect()) })
    }
}

/// A server that is down.
struct Down;

impl Reranker for Down {
    fn score<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async { Err(RerankError("connection refused".into())) })
    }
}

fn hit(path: &str, preview: &str) -> Hit {
    Hit {
        path: path.into(),
        line_start: 1,
        line_end: 2,
        symbol: None,
        score: 1.0,
        preview: preview.into(),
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

fn paths(a: &Answer) -> Vec<&str> {
    a.hits.iter().map(|h| h.path.as_str()).collect()
}

/// The better answer moves up, ties keep the fused order, and each reranked hit says so.
#[test]
fn the_top_of_an_answer_is_put_in_the_rerankers_order() {
    saman::block_on_current(async {
        let mut a = answer(vec![
            hit("a", "unrelated words"),
            hit("b", "sort a list in python with sorted"),
            hit("c", "also unrelated"),
            hit("d", "a list of things"),
        ]);
        apply(&mut a, "sort a list in python", &Overlap, TOP)
            .await
            .unwrap();
        assert_eq!(paths(&a), ["b", "d", "a", "c"]);
        assert!(a.hits.iter().all(|h| h.routes == ["vector", "rerank"]));
    })
}

/// Only the first TOP hits are scored; the others keep their places after them.
#[test]
fn hits_after_the_top_stay_after_it() {
    saman::block_on_current(async {
        let mut a = answer(vec![
            hit("a", "no"),
            hit("b", "match match"),
            hit("c", "no"),
            hit("d", "match"),
        ]);
        apply(&mut a, "match", &Overlap, 2).await.unwrap();
        assert_eq!(paths(&a), ["b", "a", "c", "d"]);
        assert_eq!(a.hits[2].routes, ["vector"], "c was not scored");
        assert_eq!(a.hits[3].routes, ["vector"], "d was not scored");
    })
}

/// A reranker that fails, or answers the wrong number of scores, leaves the answer as it was.
#[test]
fn a_failing_reranker_leaves_the_answer_alone() {
    saman::block_on_current(async {
        let hits = vec![hit("a", "x"), hit("b", "y"), hit("c", "z")];
        let mut a = answer(hits.clone());
        let e = apply(&mut a, "q", &Down, TOP).await.unwrap_err();
        assert!(e.to_string().contains("connection refused"), "{e}");
        assert_eq!(paths(&a), ["a", "b", "c"]);
        assert_eq!(a.hits, hits);
        // one hit has nothing to move
        let mut one = answer(vec![hit("a", "x")]);
        apply(&mut one, "q", &Down, TOP).await.unwrap();
        assert_eq!(paths(&one), ["a"]);
    })
}

/// The install accepts a reranker whose scores put the answering document first, and refuses the two ways a file goes
/// wrong: scores that are all alike (no rerank template), and an order that is not the answer's.
#[test]
fn the_install_proves_that_scores_vary_over_known_pairs() {
    saman::block_on_current(async {
        check_installable(&Overlap).await.unwrap();
        let flat = check_installable(&Flat).await.unwrap_err();
        assert!(matches!(flat, Refused::Flat(_)), "{flat}");
        assert!(flat.to_string().contains("rerank template"), "{flat}");
        let back = check_installable(&Backwards).await.unwrap_err();
        assert!(matches!(back, Refused::WrongOrder(_)), "{back}");
        let down = check_installable(&Down).await.unwrap_err();
        assert!(matches!(down, Refused::Failed(_)), "{down}");
        assert_eq!(CHECK_DOCS.len(), 3);
    })
}
