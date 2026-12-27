//! The engine pool (the user, 2026-11-23: one engine per GPU in v1; study §A10). Each member is one `llama-server` on
//! one device (`--device X --split-mode none`); the pool hands each whole batches, split by the members' measured
//! rates, and moves a dead member's batch to the others. A pool of one is the single engine.
//!
//! A member's rate is vectors per second, measured on the batches it embeds (a moving average) and kept with the pin
//! ([`super::engine_pick::Pin`]): the next start begins from it.

use super::engine::ENGINE_BATCH;
use super::send::Gate;
use super::sources::SourceKind;
use hrafn_embed::fingerprint::Identity;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use urdr::graph::search::{BoxFuture, EmbedError};

/// Each of JOBS' answers, in their order, all run at once in the caller.
async fn all<F: Future>(jobs: Vec<F>) -> Vec<F::Output> {
    let mut jobs: Vec<_> = jobs.into_iter().map(|j| (Box::pin(j), None)).collect();
    std::future::poll_fn(|cx| {
        let mut waits = false;
        for (job, out) in &mut jobs {
            if out.is_none() {
                match job.as_mut().poll(cx) {
                    Poll::Ready(o) => *out = Some(o),
                    Poll::Pending => waits = true,
                }
            }
        }
        match waits {
            true => Poll::Pending,
            false => Poll::Ready(()),
        }
    })
    .await;
    jobs.into_iter().filter_map(|(_, out)| out).collect()
}

/// One engine of the pool.
pub trait Lane: Send + Sync + 'static {
    /// Vectors for TEXTS; GATE is asked directly before each request that carries them ([`super::send`]).
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>>;
    fn query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>>;
    /// Why it waits now (another program uses its GPU); none while it works.
    fn holding(&self) -> Option<String> {
        None
    }
    /// What its process is doing now, in a word (`starting`, `kept warm`, `stopped`): the pool's label says it. A lane
    /// with no process of its own says none.
    fn warmth(&self) -> Option<&'static str> {
        None
    }
    /// TEXT's tokens as its model's tokenizer counts them.
    fn count<'a>(
        &'a self,
        _text: &'a str,
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<usize, EmbedError>> {
        Box::pin(async { Err(EmbedError("this engine has no tokenizer to ask".into())) })
    }
    /// Its process starts now when it is kept warm. A lane with none has nothing to start.
    fn warm(&self) {}
    /// On battery: its process ends after its idle time also when it is kept warm, until [`Lane::warm`]. A lane with none has
    /// nothing to end.
    fn rest(&self) {}
    /// The lane ends for good (the hub's stop): a process it runs ends, and so does its owner. A lane with none has
    /// nothing to end.
    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// How much of a new measurement the rate takes.
const NEW_WEIGHT: f64 = 0.5;
/// The fewest texts a measurement needs (a batch of one says little).
const MEASURE_MIN: usize = 4;

struct Member {
    id: String,
    lane: Arc<dyn Lane>,
    /// Its texts a second as measured since it was last live; none: no sample yet (new without a pin, or back from
    /// down), and it is weighed as the measured members' mean.
    rate: Mutex<Option<f64>>,
    /// Its state, written by [`Member::fail`] and [`Member::live_now`] alone.
    state: Mutex<MemberState>,
}

impl Member {
    /// Whether it is given batches now: live, or down with its wait over (it is live again from here, its old samples
    /// dropped: a rate measured before the failure would starve it of the batches that measure it again).
    fn live_now(&self) -> bool {
        let mut st = saman::lock(&self.state);
        match &*st {
            MemberState::Live => true,
            MemberState::Down { until, .. } if until.passed(crate::clock::now()) => {
                tracing::info!("search: the engine {} is given batches again", self.id);
                *st = MemberState::Live;
                *saman::lock(&self.rate) = None;
                true
            }
            MemberState::Down { .. } => false,
        }
    }

    /// It failed (WHY): left out for [`DOWN_FOR`].
    fn fail(&self, why: &str) {
        *saman::lock(&self.state) = MemberState::Down {
            reason: why.to_owned(),
            until: stund::Deadline::after(crate::clock::now(), DOWN_FOR),
        };
    }
}

/// MEMBERS' weights: each one's measured rate, or the mean of the measured ones (1 when none is measured).
fn weights(members: &[Arc<Member>]) -> Vec<f64> {
    let rates: Vec<Option<f64>> = members.iter().map(|m| *saman::lock(&m.rate)).collect();
    let measured: Vec<f64> = rates.iter().flatten().copied().collect();
    let mean = if measured.is_empty() {
        1.0
    } else {
        measured.iter().sum::<f64>() / measured.len() as f64
    };
    rates.into_iter().map(|r| r.unwrap_or(mean)).collect()
}

/// How long a member that failed is left out before it is given batches again.
pub const DOWN_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// A member's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberState {
    /// It is given batches.
    Live,
    /// It failed (the reason), and is left out until UNTIL (the hub's clock).
    Down {
        reason: String,
        until: stund::Deadline,
    },
}

/// What the pool tells whoever keeps the rates.
pub type OnRate = Box<dyn Fn(&str, f64) + Send + Sync>;

pub struct EnginePool {
    members: Vec<Arc<Member>>,
    identity: Identity,
    on_rate: Option<OnRate>,
    /// The reranking lane on the first member's GPU, when the reranker's GGUF is installed (one-engine design §3 L3.4).
    reranker: Option<Arc<super::engine::RerankEngine>>,
}

/// N texts split over WEIGHTS: each gets its share, the rounding going to the largest remainders; the shares sum to N.
pub fn split_weighted(n: usize, weights: &[f64]) -> Vec<usize> {
    let total: f64 = weights.iter().map(|w| w.max(0.0)).sum();
    if weights.is_empty() {
        return Vec::new();
    }
    if total <= 0.0 {
        let mut out = vec![n / weights.len(); weights.len()];
        out[0] += n - out.iter().sum::<usize>();
        return out;
    }
    let exact: Vec<f64> = weights
        .iter()
        .map(|w| n as f64 * w.max(0.0) / total)
        .collect();
    let mut out: Vec<usize> = exact.iter().map(|e| *e as usize).collect();
    let mut left = n - out.iter().sum::<usize>();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| {
        (exact[b] - exact[b].floor())
            .total_cmp(&(exact[a] - exact[a].floor()))
            .then(a.cmp(&b))
    });
    for i in order {
        if left == 0 {
            break;
        }
        out[i] += 1;
        left -= 1;
    }
    out
}

impl EnginePool {
    /// LANES: id, engine and its starting rate (the pin's, or 1 when none was measured).
    pub fn new(
        lanes: Vec<(String, Arc<dyn Lane>, f64)>,
        identity: Identity,
        on_rate: Option<OnRate>,
    ) -> EnginePool {
        EnginePool {
            members: lanes
                .into_iter()
                .map(|(id, lane, rate)| {
                    Arc::new(Member {
                        id,
                        lane,
                        rate: Mutex::new((rate > 0.0).then_some(rate)),
                        state: Mutex::new(MemberState::Live),
                    })
                })
                .collect(),
            identity,
            on_rate,
            reranker: None,
        }
    }

    /// The pool with its reranking lane.
    pub fn with_reranker(
        mut self,
        reranker: Option<Arc<super::engine::RerankEngine>>,
    ) -> EnginePool {
        self.reranker = reranker;
        self
    }

    /// The reranking lane, when the reranker is installed.
    pub fn reranker(&self) -> Option<Arc<super::engine::RerankEngine>> {
        self.reranker.clone()
    }

    /// Every member that is kept warm starts now ([`Lane::warm`]).
    pub fn warm(&self) {
        for m in &self.members {
            m.lane.warm();
        }
    }

    /// Every member ends after its idle time, also one that is kept warm ([`Lane::rest`]).
    pub fn rest(&self) {
        for m in &self.members {
            m.lane.rest();
        }
    }

    /// Every member's engine and the reranking lane end for good (the hub's stop): their processes end, and each owner.
    pub async fn stop(&self) {
        for m in &self.members {
            m.lane.stop().await;
        }
        if let Some(r) = &self.reranker {
            r.stop().await;
        }
    }

    /// The pool's identity, its label saying what the engines' processes do now (`the engine (m on gpu, kept warm)`,
    /// `…, starting)`): a label is for display only and is read from the engines' own state each time, never from a
    /// setting, so it can not say `warm` while a process starts.
    pub fn identity(&self) -> Identity {
        let mut id = self.identity.clone();
        let words: std::collections::BTreeSet<&str> = self
            .members
            .iter()
            .filter_map(|m| m.lane.warmth())
            .collect();
        if let Some(base) = id.label.strip_suffix(')')
            && !words.is_empty()
        {
            let words: Vec<&str> = words.into_iter().collect();
            id.label = format!("{base}, {})", words.join("/"));
        }
        id
    }

    /// The members' ids and weights now (the measured rate, or the measured members' mean).
    pub fn rates(&self) -> Vec<(String, f64)> {
        let weights = weights(&self.members);
        self.members
            .iter()
            .zip(weights)
            .map(|(m, w)| (m.id.clone(), w))
            .collect()
    }

    /// The members' ids and states now.
    pub fn members(&self) -> Vec<(String, MemberState)> {
        self.members
            .iter()
            .map(|m| (m.id.clone(), saman::lock(&m.state).clone()))
            .collect()
    }

    /// The members given batches now (a down member whose wait is over comes back).
    fn alive(&self) -> Vec<Arc<Member>> {
        self.members
            .iter()
            .filter(|m| m.live_now())
            .cloned()
            .collect()
    }

    /// Vectors for TEXTS in their order: one share per live member by its rate, all at once; a member that fails is
    /// left out for [`DOWN_FOR`] (when another is left) and its share goes to the others. A text over the model's tokens
    /// is the text's fault, no member's: the pool answers with that error and every member stays live.
    ///
    /// The shares run in the caller, with no task of their own: a caller that ends (its project closed) takes them with
    /// it, and the engine drops a request whose caller is gone.
    pub async fn embed_docs(
        &self,
        texts: &[String],
        gate: &Gate,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let mut todo: Vec<usize> = (0..texts.len()).collect();
        while !todo.is_empty() {
            let alive = self.alive();
            if alive.is_empty() {
                return Err(EmbedError("every engine of the pool failed".into()));
            }
            let weights = weights(&alive);
            let shares = split_weighted(todo.len(), &weights);
            let mut jobs = Vec::new();
            let mut at = 0;
            for (m, n) in alive.iter().zip(shares) {
                if n == 0 {
                    continue;
                }
                let ids: Vec<usize> = todo[at..at + n].to_vec();
                at += n;
                let batch: Vec<String> = ids.iter().map(|&i| texts[i].clone()).collect();
                let m = m.clone();
                jobs.push(async move {
                    let begun = crate::clock::real_now();
                    let got = m.lane.embed(&batch, gate).await;
                    (ids, m, batch.len(), begun.elapsed(), got)
                });
            }
            let mut retry = Vec::new();
            let mut last_error = None;
            for (ids, m, n, took, got) in all(jobs).await {
                match got {
                    Ok(vectors) if vectors.len() == ids.len() => {
                        self.measured(&m, n, took);
                        for (i, v) in ids.into_iter().zip(vectors) {
                            out[i] = Some(v);
                        }
                    }
                    other => {
                        let why = match other {
                            Ok(v) => EmbedError(format!(
                                "the engine {} answered {} vectors for {} texts",
                                m.id,
                                v.len(),
                                ids.len()
                            )),
                            Err(e) => e,
                        };
                        // what the gate refuses is no member's failure
                        if alive.len() == 1
                            || super::engine::too_long(&why)
                            || gate.may().await.is_err()
                        {
                            return Err(why);
                        }
                        tracing::warn!(
                            "search: the engine {} failed; its batch moves: {}",
                            m.id,
                            why.0
                        );
                        m.fail(&why.0);
                        last_error = Some(why);
                        retry.extend(ids);
                    }
                }
            }
            if self.alive().is_empty() {
                return Err(last_error.unwrap_or_else(|| EmbedError("every engine failed".into())));
            }
            retry.sort_unstable();
            todo = retry;
        }
        Ok(out.into_iter().map(Option::unwrap_or_default).collect())
    }

    fn measured(&self, m: &Member, n: usize, took: std::time::Duration) {
        if n < MEASURE_MIN || took.is_zero() {
            return;
        }
        let new = n as f64 / took.as_secs_f64();
        let rate = {
            let mut r = saman::lock(&m.rate);
            let rate = r.map_or(new, |old| old * (1.0 - NEW_WEIGHT) + new * NEW_WEIGHT);
            *r = Some(rate);
            rate
        };
        if let Some(f) = &self.on_rate {
            f(&m.id, rate);
        }
    }

    /// The vector of query Q, from the fastest live member.
    pub async fn embed_query(
        &self,
        q: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<f32>, EmbedError> {
        let alive = self.alive();
        let best = alive
            .iter()
            .zip(weights(&alive))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(m, _)| m)
            .ok_or_else(|| EmbedError("every engine of the pool failed".into()))?;
        best.lane.query(q, instruction).await
    }

    /// TEXT's tokens, counted by a live member (every member runs the same model, so the first one that answers is
    /// the count).
    pub async fn count_tokens(&self, text: &str, gate: &Gate) -> Result<usize, EmbedError> {
        let mut last = EmbedError("every engine of the pool failed".into());
        for m in self.alive() {
            match m.lane.count(text, gate).await {
                Ok(n) => return Ok(n),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
}

impl super::DocEmbedder for EnginePool {
    fn identity(&self) -> Option<Identity> {
        Some(self.identity.clone())
    }

    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.identity.clone()) })
    }

    fn source_id(&self) -> String {
        "llama".into()
    }

    /// The members that wait, with their devices: `CUDA0: <why>; ROCm1: <why>`.
    fn holding(&self) -> Option<String> {
        let held: Vec<String> = self
            .alive()
            .iter()
            .filter_map(|m| m.lane.holding().map(|w| format!("{}: {w}", m.id)))
            .collect();
        (!held.is_empty()).then(|| held.join("; "))
    }

    fn source_kind(&self) -> SourceKind {
        SourceKind::LocalEngine
    }

    /// One engine's batch per live member, so each stays as busy as alone.
    fn max_batch(&self) -> usize {
        ENGINE_BATCH * self.alive().len().max(1)
    }

    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(EnginePool::embed_docs(self, texts, gate))
    }
}

/// The pool's tokenizer as Hrafn's chunker asks for it: the model's own limit, the engine's own count.
pub struct PoolTokens {
    pub pool: Arc<EnginePool>,
    /// Asked directly before each text that is counted.
    pub gate: Gate,
}

impl hrafn::TokenCount for PoolTokens {
    fn limit(&self) -> usize {
        self.pool.identity.record.max_tokens as usize
    }

    fn count<'a>(&'a self, text: &'a str) -> BoxFuture<'a, std::io::Result<usize>> {
        Box::pin(async move {
            match self.pool.count_tokens(text, &self.gate).await {
                Ok(n) => Ok(n),
                // held is no missing tokenizer: the cut stops, so it does not come out another way
                Err(e) => Err(match self.gate.may().await {
                    Err(held) => hrafn::tokens::held(held.0),
                    Ok(_) => std::io::Error::other(e.0),
                }),
            }
        })
    }
}

impl crate::embed::RecordEmbedder for EnginePool {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a crate::embed::Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move { EnginePool::embed_docs(self, texts, &judged.gate()).await })
    }
}

impl urdr::graph::search::Embedder for EnginePool {
    fn embed_query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(EnginePool::embed_query(self, q, instruction))
    }

    fn embed<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        crate::embed::no_list_to_ask()
    }

    /// The fingerprint's hex: the key of the entity vectors it makes.
    fn model(&self) -> String {
        self.identity.fp.hex()
    }
}
