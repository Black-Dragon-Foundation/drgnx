//! The reranker (one-engine design §3 Layer 3, item 4): a cross-encoder that scores the top of the fused list against the
//! question and moves the better ones up. The model and its engine are the hub's (`muninn`: Qwen3-Reranker-0.6B on the
//! engine pool's `llama-server --reranking`); this module is what does not depend on them.
//!
//! - [`Reranker`] scores documents against a question; [`apply`] reorders the first [`TOP`] hits of an answer by those
//!   scores (the rest keep their places after them) and marks each reordered hit with the route `rerank`. A reranker that
//!   fails leaves the answer as it was and says so: a hit is never lost or invented.
//! - [`check_installable`] is the install's proof. A reranker file that lacks its rerank chat template scores every pair
//!   near zero, so the install asks a known set of pairs and refuses a model whose scores do not tell the answering
//!   document from the others.
//!
//! Whether it is on by default is the eval's to decide (a significant MRR@10 gain at no more than 40 ms): off until then.

use crate::query::Answer;
use std::future::Future;
use std::pin::Pin;

/// How many of the fused list's first hits are reranked.
pub const TOP: usize = 30;

/// A reranker's failure, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerankError(pub String);

impl std::fmt::Display for RerankError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the reranker: {}", self.0)
    }
}

impl std::error::Error for RerankError {}

/// A boxed future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Scores documents against a question.
pub trait Reranker: Send + Sync {
    /// One score for each of DOCS, in their order: higher is the better answer to QUERY.
    fn score<'a>(
        &'a self,
        query: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>>;
}

/// ANSWER's first TOP hits (at most) put in the order of RR's scores of their previews, best first; a tie keeps the
/// fused order; the hits after TOP stay where they are. Every hit that moved or was scored has the route `rerank`.
/// Nothing changes when the reranker fails or answers other than one score a hit.
pub async fn apply(
    answer: &mut Answer,
    query: &str,
    rr: &dyn Reranker,
    top: usize,
) -> Result<(), RerankError> {
    let n = answer.hits.len().min(top);
    if n < 2 {
        return Ok(());
    }
    let docs: Vec<String> = answer.hits[..n].iter().map(|h| h.preview.clone()).collect();
    let scores = rr.score(query, &docs).await?;
    if scores.len() != n || scores.iter().any(|s| !s.is_finite()) {
        return Err(RerankError(format!(
            "{} usable scores for {n} documents",
            scores.iter().filter(|s| s.is_finite()).count()
        )));
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]).then(a.cmp(b)));
    let mut head: Vec<crate::query::Hit> = Vec::with_capacity(n);
    for i in order {
        let mut h = answer.hits[i].clone();
        h.routes.push("rerank");
        head.push(h);
    }
    head.extend(answer.hits.drain(n..));
    answer.hits = head;
    Ok(())
}

/// [`crate::query::search`], then, when RR is given, the first [`TOP`] hits reranked ([`apply`]) and the answer cut to
/// Q's `k`. The search is asked for at least [`TOP`] hits so there is a top to rerank. A reranker that fails leaves the
/// fused order and says why in the answer's notice. Without RR it is `search`, unchanged.
pub async fn search_reranked(
    store: &crate::CodeStore,
    q: &crate::query::Query,
    view: crate::View,
    qvec: Option<(&crate::cache::VectorCache, &[f32])>,
    now: &crate::query::NowText,
    rr: Option<&dyn Reranker>,
) -> Result<Answer, crate::StoreError> {
    let mut a = search_reranked_with(store, q, view, qvec, now, Default::default(), rr).await?;
    a.hits = crate::query::mix(a.hits, q.k.max(1) as usize, |h| h.docs);
    Ok(a)
}

/// [`search_reranked`] over the store and EXTRA ([`crate::query::search_with`]).
pub async fn search_reranked_with(
    store: &crate::CodeStore,
    q: &crate::query::Query,
    view: crate::View,
    qvec: Option<(&crate::cache::VectorCache, &[f32])>,
    now: &crate::query::NowText,
    extra: std::sync::Arc<crate::query::Extra>,
    rr: Option<&dyn Reranker>,
) -> Result<Answer, crate::StoreError> {
    let Some(rr) = rr else {
        return crate::query::search_with(store, q, view, qvec, now, extra).await;
    };
    let k = q.k.max(1) as usize;
    let mut wide = q.clone();
    wide.k = q.k.max(TOP as u32);
    let mut a = crate::query::search_with(store, &wide, view, qvec, now, extra).await?;
    // the reranker orders the code group only: the docs of `Auto` stay as they are
    let (docs, code): (Vec<_>, Vec<_>) = a.hits.drain(..).partition(|h| h.docs);
    a.hits = code;
    if let Err(e) = apply(&mut a, &q.text, rr, TOP).await {
        a.say(crate::query::VectorsWhy::Rerank(
            crate::query::RerankWhy::Failed(e.to_string()),
        ));
    }
    a.hits.truncate(k);
    a.hits.extend(docs.into_iter().take(k));
    Ok(a)
}

/// The question the install asks.
pub const CHECK_QUERY: &str = "how do I sort a list in Python";
/// The documents it asks about: the first answers the question, the others do not.
pub const CHECK_DOCS: [&str; 3] = [
    "Use sorted(items) to get a new sorted list, or items.sort() to sort a Python list in place.",
    "The quick brown fox jumps over the lazy dog, a sentence that holds every letter of the alphabet.",
    "Bananas ripen faster in a paper bag beside an apple, which gives off ethylene.",
];

/// Why a reranker is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It did not answer, or answered another number of scores.
    Failed(String),
    /// Its scores do not tell the known pairs apart (a file without its rerank template scores every pair the same).
    Flat(Vec<String>),
    /// The answering document did not score the highest.
    WrongOrder(Vec<String>),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Failed(w) => write!(f, "the reranker does not answer: {w}"),
            Refused::Flat(s) => write!(
                f,
                "the reranker scores the known pairs alike ({}): its file lacks the rerank template",
                s.join(", ")
            ),
            Refused::WrongOrder(s) => write!(
                f,
                "the reranker ranks a document that does not answer the question first ({})",
                s.join(", ")
            ),
        }
    }
}

impl std::error::Error for Refused {}

/// Accepts RR when its scores for [`CHECK_DOCS`] against [`CHECK_QUERY`] differ and the first scores the highest.
pub async fn check_installable(rr: &dyn Reranker) -> Result<(), Refused> {
    let docs: Vec<String> = CHECK_DOCS.iter().map(|d| (*d).to_owned()).collect();
    let scores = rr
        .score(CHECK_QUERY, &docs)
        .await
        .map_err(|e| Refused::Failed(e.0))?;
    if scores.len() != docs.len() || scores.iter().any(|s| !s.is_finite()) {
        return Err(Refused::Failed(format!(
            "{} usable scores for {} documents",
            scores.iter().filter(|s| s.is_finite()).count(),
            docs.len()
        )));
    }
    let shown: Vec<String> = scores.iter().map(|s| format!("{s:.4}")).collect();
    let (lo, hi) = scores
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
    // equal to the precision of the answer a server gives: the same score, not a small difference
    if shown.iter().all(|s| *s == shown[0]) || hi - lo <= f32::EPSILON {
        return Err(Refused::Flat(shown));
    }
    if scores[0] <= scores[1] || scores[0] <= scores[2] {
        return Err(Refused::WrongOrder(shown));
    }
    Ok(())
}
