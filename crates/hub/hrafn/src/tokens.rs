//! The token budget (stub: the trait the tests are written against; the store does not fit chunks to it yet).

use std::io;
use urdr::graph::search::BoxFuture;

/// The embedding model's tokenizer, as the hub's engine runs it.
pub trait TokenCount: Send + Sync {
    /// The model's stated limit, in tokens.
    fn limit(&self) -> usize;
    /// TEXT's tokens as the model's tokenizer counts them.
    fn count<'a>(&'a self, text: &'a str) -> BoxFuture<'a, io::Result<usize>>;
}
