//! The hub's call to the editors (docs/develop/hub.md, "Crates of the hub"): the lines waiting for one client
//! ([`Outbox`]), the editors the agents' settings tools ask ([`editors::Editors`]), where an event goes ([`Sink`]),
//! and what the agents' entries look like on the wire to an editor: [`wire`] (and the pace of the snapshots for
//! sessions it does not show), [`markdown`] (a message as blocks, patched as it streams), [`tool_output`] (a tool call's
//! output by byte range) and [`attention`] (what waits on the user across the sessions).

pub mod attention;
pub mod editors;
pub mod markdown;
pub mod outbox;
pub mod pure;
mod sink;
pub mod tool_output;
pub mod wire;

#[cfg(feature = "test-hooks")]
pub use outbox::{Hold, set_hold};
pub use outbox::{MAX_QUEUED, Outbox, STUCK_AFTER};
pub use sink::{Delivery, Sink};

// the standards crates under the names this code has always used them by (`crate::clock::now`, `crate::soft::done`)
use eykt::clock;
use stofn::soft;

use runstav::line::MAX_HUB_LINE;
use runstav::wire::Event;
use serde_json::Value;
use std::sync::Arc;

/// EVENT with DATA as the line a subscriber gets; none (logged) over 16 MiB.
pub fn event_line(event: &str, data: Value) -> Option<Arc<str>> {
    let text = serde_json::to_string(&Event {
        event: event.into(),
        data,
    })
    .expect("an event serializes");
    if text.len() > MAX_HUB_LINE {
        tracing::warn!(
            event,
            bytes = text.len(),
            "an event over 16 MiB was not sent"
        );
        return None;
    }
    Some(format!("{text}\n").into())
}
