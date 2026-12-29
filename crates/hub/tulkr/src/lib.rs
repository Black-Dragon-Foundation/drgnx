//! Tulkr, the hub's client of language servers (docs/develop/hub.md): JSON-RPC to one server over its stdio. It knows
//! nothing of any language and starts no program: its caller gives it the two ends of a server's stdio.

use eykt::clock;

pub mod client;
#[cfg(feature = "test-hooks")]
pub mod mock;
pub mod notices;
pub mod place;
pub mod ready;
#[cfg(test)]
mod tests_client;
#[cfg(test)]
mod tests_place;
#[cfg(test)]
mod tests_ready;
