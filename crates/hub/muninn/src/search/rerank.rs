//! The reranker's client: `llama-server --reranking --pooling rank` answers `POST /v1/rerank` (one-engine design §3
//! Layer 3, item 4). It is the same engine process kind the embedder uses, so the pool's devices and limits hold. This is
//! only the request and its answer; the model's install row and the engine's start are the hub's, and the reranker is not
//! used until the eval shows it earns its place (`hrafn::rerank`).

use super::send::Gate;
use hrafn::rerank::{BoxFuture, RerankError, Reranker};
use serde_json::{Value, json};

/// A reranking `llama-server` on 127.0.0.1:PORT.
pub struct LlamaRerank {
    port: u16,
    /// The texts it ranks are a project's files: asked directly before the request.
    gate: Gate,
}

impl LlamaRerank {
    pub fn new(port: u16, gate: Gate) -> LlamaRerank {
        LlamaRerank { port, gate }
    }
}

impl Reranker for LlamaRerank {
    fn score<'a>(
        &'a self,
        query: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async move {
            let body = json!({"query": query, "documents": docs, "top_n": docs.len()});
            let (status, body) =
                super::engine::http_text(self.port, "/v1/rerank", &body, &self.gate)
                    .await
                    .map_err(|e| match e {
                        super::engine::Wire::Held(why) | super::engine::Wire::Broke(why) => {
                            RerankError(why)
                        }
                    })?;
            if status != 200 {
                let said: String = String::from_utf8_lossy(&body).chars().take(200).collect();
                return Err(RerankError(format!("the engine answered {status}: {said}")));
            }
            scores_of(&body, docs.len())
        })
    }
}

/// The scores in a rerank answer BODY, one for each of N documents in their order (the engine lists the results best
/// first, each with the `index` of its document).
fn scores_of(body: &[u8], n: usize) -> Result<Vec<f32>, RerankError> {
    let v: Value = serde_json::from_slice(body)
        .map_err(|e| RerankError(format!("the engine answered what is not scores: {e}")))?;
    let results = v["results"]
        .as_array()
        .ok_or_else(|| RerankError("the engine's answer has no results".into()))?;
    let mut scores: Vec<Option<f32>> = vec![None; n];
    for r in results {
        let (i, s) = (r["index"].as_u64(), r["relevance_score"].as_f64());
        match (i, s) {
            (Some(i), Some(s)) if (i as usize) < n => scores[i as usize] = Some(s as f32),
            _ => {
                return Err(RerankError(format!(
                    "a result the engine gave is not a score: {r}"
                )));
            }
        }
    }
    scores
        .into_iter()
        .enumerate()
        .map(|(i, s)| s.ok_or_else(|| RerankError(format!("no score for document {i}"))))
        .collect()
}
