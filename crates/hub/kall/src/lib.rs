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

// the standards crates under the names this code has always used them by (`crate::clock::now`, `annall::done`)
use eykt::clock;

use runstav::line::MAX_HUB_LINE;
use runstav::wire::{Event, too_large_event};
use serde_json::Value;
use std::sync::Arc;

/// EVENT with DATA as the line a subscriber gets.  An event over [`MAX_HUB_LINE`] is not dropped: its subscribers get
/// the event `too-large` with its name, its size and the limit, and read again what it announced (logged too).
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
            "an event over the hub's line limit became a too-large event"
        );
        let notice = too_large_event(Some(event), text.len() as u64, MAX_HUB_LINE as u64);
        let notice = serde_json::to_string(&notice).expect("an event serializes");
        return Some(format!("{notice}\n").into());
    }
    Some(format!("{text}\n").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn huge() -> Value {
        Value::String("x".repeat(MAX_HUB_LINE + 1))
    }

    /// [14a] an event over the limit is not dropped with a log line: its subscribers get the event `too-large`, with
    /// the event's name and its size, so they read again what it announced
    #[test]
    fn an_event_over_the_limit_is_a_too_large_event() {
        let line = event_line("bus/change", huge()).expect("a notice line, not none");
        assert!(
            line.ends_with('\n') && line.len() < 1024,
            "{} bytes",
            line.len()
        );
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["event"], "too-large", "{line}");
        assert_eq!(v["data"]["event"], "bus/change");
        assert_eq!(v["data"]["limit"], MAX_HUB_LINE);
        assert!(v["data"]["bytes"].as_u64().unwrap() > MAX_HUB_LINE as u64);
        let small = event_line("a", json!(1)).unwrap();
        assert_eq!(&*small, "{\"event\":\"a\",\"data\":1}\n");
    }

    /// [14a] the same for an event sent to one connection
    #[test]
    fn a_connections_event_over_the_limit_is_a_too_large_event() {
        let out = Outbox::new(1);
        out.event("flood", huge());
        let lines = out.take_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let v: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(v["event"], "too-large", "{}", lines[0]);
        assert_eq!(v["data"]["event"], "flood");
    }
}
