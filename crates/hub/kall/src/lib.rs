//! The hub's call to the editors (docs/develop/hub.md, "Crates of the hub"): the lines waiting for one client
//! ([`Outbox`]), the editors the agents' settings tools ask ([`editors::Editors`]), where an event goes ([`Sink`]),
//! and what the agents' entries look like on the wire to an editor: [`wire`] (and the pace of the snapshots for
//! sessions it does not show), [`markdown`] (a message as blocks, patched as it streams), [`tool_output`] (a tool call's
//! output by byte range) and [`attention`] (what waits on the user across the sessions).

pub mod attention;
pub mod editors;
pub mod markdown;
pub mod tool_output;
pub mod wire;
