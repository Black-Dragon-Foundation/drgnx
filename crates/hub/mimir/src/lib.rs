//! mimir: a tools-only MCP server for both protocol eras (docs/develop/runtime.md, "mimir").
//!
//! - [`jsonrpc_glue`]: MCP's use of runstav's JSON-RPC 2.0 module.
//! - [`version`]: the protocol versions and the negotiation of `initialize`.
//! - [`tool`]: the [`Tool`] trait a server's tools implement, and [`typed`], their arguments' schema and check.
//! - [`server`]: one connection's loop, newline-delimited JSON-RPC.
//! - [`bridge`]: the bridge's redial state machine, generic over a connector.
//!
//! Self-contained: no drgnx type in its API.

pub mod bridge;
pub mod fail;
pub mod jsonrpc_glue;
pub mod server;
pub mod tool;
pub mod version;

pub use fail::{Code, Fail};
pub use server::{End, Limits, Provider, ServerInfo, serve, serve_dynamic};
pub use tool::{ArgsError, BoxFuture, Tool, ToolResult, Typed, typed};

/// Test hook (`test-hooks` builds only): the hub dies here, at once, when `DRGNX_TEST_DIE_AT` names POINT, so a row
/// can stop it between two writes instead of timing it. The server calls it as `mcp-call`, when a `tools/call`
/// arrives and before the tool runs.
pub fn die_at(point: &str) {
    if cfg!(feature = "test-hooks") && stig::var("DRGNX_TEST_DIE_AT").as_deref() == Some(point) {
        std::process::exit(9);
    }
}
