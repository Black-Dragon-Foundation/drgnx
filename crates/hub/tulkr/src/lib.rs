//! Tulkr, the hub's client of language servers (docs/develop/hub.md): JSON-RPC to one server over its stdio. It knows
//! nothing of any language and starts no program: its caller gives it the two ends of a server's stdio.

use eykt::clock;

pub mod answers;
pub mod client;
pub mod host;
#[cfg(feature = "test-hooks")]
pub mod mock;
pub mod notices;
pub mod place;
pub mod ready;
pub mod server;
pub mod service;
pub mod snippet;
#[cfg(any(test, feature = "test-hooks"))]
mod stand_in;
#[cfg(test)]
mod tests_client;
#[cfg(test)]
mod tests_place;
#[cfg(test)]
mod tests_ready;
pub mod turn;
pub mod view;
