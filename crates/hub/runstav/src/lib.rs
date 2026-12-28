//! The hub protocol's contract on the Rust side (docs/develop/runtime.md, "runstav").
//!
//! - [`wire`]: requests, answers, errors and events as they cross the socket (one JSON object per line).
//! - [`line`]: the line limits and the strict parse of one line (duplicate keys and deep nesting refused).
//! - [`editor`]: what `drgnx` and the editor it starts say to each other.
//! - [`decode`]: typed decode of params, with the path of a failure and the keys it dropped.
//! - [`proof`]: the cap, the nonces and the HMAC proofs of `hello`.
//! - [`paths`]: where the data dir, the socket, the cap, the lock and the sessions' sockets are.
//! - [`stores`]: where each of the hub's stores is, with the number of its folder.
//! - [`service`]: the services the hub keeps as processes of their own, and the lines of their link.
//! - [`registry`]: every method, its classes, schemas and `writes` flag; the JSON and the table the hub prints.
//! - [`methods`]: each method's params and result types; [`types`]: the named input types; [`events`]: the event
//!   types.
//! - [`text`]: the one sanitizer for user-visible text; [`url`]: the URL rule and the provider-base rule.
//! - [`secret_text`]: a `hulda::Secret` token as the plain string on the wire.
//! - [`secrets`]: the one list of secret patterns, for refusing credentials in stored text.
//! - [`recording`]: live recordings' format, normalizers, match key, secret scrub and lint.

pub mod call;
pub mod cap;
pub mod control;
pub mod decode;
pub mod editor;
pub mod events;
pub mod install;
pub mod jsonrpc;
pub mod line;
pub mod methods;
pub mod page;
pub mod path_text;
pub mod paths;
pub mod proof;
pub mod recording;
pub mod registry;
pub mod secret_text;
pub mod secrets;
pub mod service;
#[cfg(test)]
mod size_check;
pub mod stores;
pub mod text;
pub mod types;
pub mod url;
pub mod wire;

/// What the unit tests read and write files with: through eitri (the `files` standard), whatever the file's size.
#[cfg(test)]
pub(crate) mod testfs {
    use std::path::Path;

    const CAP: u64 = 256 << 20;

    pub fn write(
        b: &saman::Blocking,
        path: impl AsRef<Path>,
        bytes: impl AsRef<[u8]>,
    ) -> Result<(), eitri::FsError> {
        eitri::replace_file(b, path.as_ref(), bytes.as_ref())
    }

    pub fn read(b: &saman::Blocking, path: impl AsRef<Path>) -> Result<String, eitri::FsError> {
        eitri::read_string(b, path.as_ref(), CAP)
    }
}
