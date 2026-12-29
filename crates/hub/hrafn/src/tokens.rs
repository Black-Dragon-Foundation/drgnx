//! The token budget (one-engine design §3a.6): no chunk text reaches the embedding model longer than the model
//! allows, counted in the model's own tokens.
//!
//! - **The limit** is the model's stated `max_tokens` ([`TokenCount::limit`]), cut at exactly: a text of LIMIT tokens
//!   fits and one of LIMIT + 1 does not. There is no margin.
//! - **The count** is the embedding engine's tokenizer (`llama-server`'s `/tokenize`, through [`TokenCount::count`]),
//!   with the special tokens the engine adds ([`SPECIAL_TOKENS`]). A text of at most LIMIT − [`SPECIAL_TOKENS`] bytes
//!   fits whatever the tokenizer says (a token is at least one byte), so only a longer text is counted; the engine is
//!   asked for those alone, which are rare (a chunk holds [`crate::chunk::BUDGET`] non-whitespace characters).
//! - **Fitting** ([`crate::index::build_fitted`]): a file that has a chunk over the limit is chunked again with half the
//!   character budget, until every chunk that is embedded fits. Without a counter (no engine is set up), or when it
//!   fails, a text over the byte bound counts as over: the bound is the one thing known without a tokenizer, and a
//!   text split for it is never wrong, only smaller.
//! - **Where it is set:** [`crate::CodeStore::set_token_count`], by the hub when its embedding engine is the project's
//!   source; the store keeps it for tier 1 and the overlay (their one `build` path).

use std::io;
use urdr::graph::search::BoxFuture;

/// The tokens an embedding request adds to a text: the end-of-text token that last-token pooling reads, and one
/// spare (what the engine counts on top of `/tokenize`).
pub const SPECIAL_TOKENS: usize = 2;

/// The limit in tokens when no counter is set: the shared fingerprint's (Qwen3-Embedding's 8,192).
pub const DEFAULT_LIMIT: usize = 8192;

/// The fewest non-whitespace characters a refit chunk budget goes down to (a chunk this short fits any limit).
pub(crate) const MIN_BUDGET: usize = 8;

/// The embedding model's tokenizer, as the hub's engine runs it.
pub trait TokenCount: Send + Sync {
    /// The model's stated limit, in tokens.
    fn limit(&self) -> usize;
    /// TEXT's tokens exactly as the model's tokenizer counts them, the special tokens included. An error (the engine
    /// is not there, or refused) leaves the byte bound to decide; [`held`] stops the cut.
    fn count<'a>(&'a self, text: &'a str) -> BoxFuture<'a, io::Result<usize>>;
}

/// The error of a counter that may send no text now, with WHY. It is no missing tokenizer: a cut by the byte bound in
/// its place would give the file other chunks, so other keys, and the index would then depend on when the hold was.
pub fn held(why: String) -> io::Error {
    io::Error::other(HeldCount(why))
}

#[derive(Debug)]
struct HeldCount(String);

impl std::fmt::Display for HeldCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HeldCount {}

/// Whether TEXT fits LIMIT tokens: by its bytes when they are enough, else by COUNTER's count, else (no counter, or it
/// failed) not. An error is [`held`]'s: the caller cuts and stores nothing of the file.
pub async fn fits(text: &str, limit: usize, counter: Option<&dyn TokenCount>) -> io::Result<bool> {
    if text.len() + SPECIAL_TOKENS <= limit {
        return Ok(true);
    }
    let Some(c) = counter else {
        return Ok(false);
    };
    match c.count(text).await {
        Ok(n) => Ok(n <= limit),
        Err(e) if e.get_ref().is_some_and(|e| e.is::<HeldCount>()) => Err(e),
        Err(_) => Ok(false),
    }
}
