//! Holl (*höll*, the hall): the hub itself (docs/develop/hub.md, "Crates of the hub"): the server, the front, the
//! connections, the sessions and every method handler that takes the front. The binary `ratatoskr` is above it. The
//! crate holds only the list of the open projects ([`projects`]); the next step of the split moves the rest in from
//! `ratatoskr`.

pub mod projects;
