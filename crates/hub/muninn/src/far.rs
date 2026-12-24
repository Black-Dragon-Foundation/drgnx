//! The hub and its search as two processes: each port over a link (docs/develop/hub.md, "Services").
//!
//! - In the process of the search, [`FarHost`] is the hub ([`crate::host::Host`]): each method is one call `host/…`. In the
//!   hub, [`answer_host`] answers it with the real one.
//! - In the hub, [`FarIndex`] is the search ([`crate::index::Index`]): each method is one call `index/…`, and a row of the
//!   wire is that row. In the process, [`answer_index`] and [`answer_row`] answer it with [`crate::index::Here`].
//!
//! Rules of both:
//! - **A call is on its way when the method returns,** where the port says that the order of the calls counts. The side that
//!   answers does such a step in [`answer_host`] itself, not in the future that it gives back.
//! - **An answer that does not come is never an answer.** Each method says in its own words that the other side is not
//!   there: an error, or the value that the port has for "it is not known".
//! - **No value is in an error of the form.** An answer can hold the user's text or a token.
//! - **A line has a limit** ([`runstav::line::MAX_HUB_LINE`]). Texts go in pieces ([`texts`]), and the watcher's events in
//!   batches, each after the answer to the one before.

use hattr::host::Boxed;
use runstav::wire::{Error, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(crate) mod any_path;
mod host;
mod index;
mod shapes;
mod stores;
#[cfg(test)]
mod tests;
mod texts;

pub use host::{FarHost, answer_host, tell_host};
pub use index::{Answered, FarIndex, answer_index, answer_row};
pub use stores::tell_stores;

/// The answer of the other side, or why there is none.
pub type Reply = Boxed<'static, Result<Value, Error>>;

/// The link, as the two ports use it.
pub trait Wire: Send + Sync {
    /// Sends the call METHOD with PARAMS. It is in the queue of the link, after each call before it, when this returns. An
    /// error: it was not sent.
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error>;
    /// Tells the other side EVENT, in the same queue. False: the link has ended.
    fn tell(&self, event: &'static str, data: Value) -> bool;
}

/// The answer to the call METHOD with PARAMS as a T; the call is on its way when this returns.
fn ask<T: DeserializeOwned>(
    wire: &dyn Wire,
    method: &'static str,
    params: impl Serialize,
) -> Boxed<'static, Result<T, Error>> {
    let sent = coded(method, params).and_then(|params| wire.call(method, params));
    Box::pin(async move { read(method, sent?.await?) })
}

/// The answer that F gives to a question with the PARAMS of METHOD. F begins before this returns; its future runs later.
fn answer<P: DeserializeOwned, T: Serialize, F>(
    method: &'static str,
    params: Value,
    f: impl FnOnce(P) -> F,
) -> Reply
where
    F: Future<Output = Result<T, Error>> + Send + 'static,
{
    let answers = read(method, params).map(f);
    Box::pin(async move { coded(method, answers?.await?) })
}

/// VALUE as JSON, for METHOD.
fn coded(method: &str, value: impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| other_form(method))
}

/// VALUE, which came for METHOD, as a T.
fn read<T: DeserializeOwned>(method: &str, value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| other_form(method))
}

/// The two sides do not agree on the form of METHOD. The value is not in it, and neither is serde's error, which quotes it.
fn other_form(method: &str) -> Error {
    Error::new(
        ErrorCode::Internal,
        format!("`{method}` has a form that the other process does not read"),
    )
}

/// E for a method whose errors are villa's: the other side is not there.
fn unavailable(e: Error) -> villa::Error {
    villa::Error::unavailable(e.message)
}
