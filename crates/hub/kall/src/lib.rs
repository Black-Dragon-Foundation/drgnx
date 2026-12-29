//! The hub's call to the editors (docs/develop/hub.md, "Crates of the hub"): the lines waiting for one client
//! ([`Outbox`]), the editors the agents' settings tools ask ([`editors::Editors`]), where an event goes ([`Sink`]),
//! and what the agents' entries look like on the wire to an editor: [`wire`] (and the pace of the snapshots for
//! sessions it does not show), [`markdown`] (a message as blocks, patched as it streams), [`tool_output`] (a tool call's
//! output by byte range) and [`attention`] (what waits on the user across the sessions).

pub mod attention;
pub mod editors;
mod holders;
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

use runstav::cap::Truncated;
use runstav::line::MAX_HUB_LINE;
use runstav::wire::{Event, too_large_event};
use serde_json::Value;
use std::sync::Arc;

/// The lists of RESULT (the answer of METHOD) cut to the caps of the method's schema, and the cuts, which the answer
/// carries as `truncated`.  A cut means a cap or a size class is wrong, so each is logged (method, path, count).  Every
/// answer the hub sends passes here (`ratatoskr::front::answer_line`).
pub fn cut_result(method: Option<&str>, result: &mut Value) -> Vec<Truncated> {
    let cuts = method
        .and_then(runstav::registry::result_caps)
        .map(|c| c.cut(result))
        .unwrap_or_default();
    for c in &cuts {
        tracing::warn!(method, path = %c.path, left = c.left, "a list of an answer was cut to its cap");
    }
    cuts
}

/// The lists of DATA (the data of the event EVENT) cut to the caps of the event's schema, as [`cut_result`] does for an
/// answer.  Every event the hub sends passes here ([`event_line`]).
pub fn cut_event(event: &str, data: &mut Value) -> Vec<Truncated> {
    let cuts = runstav::events::event_caps(event)
        .map(|c| c.cut(data))
        .unwrap_or_default();
    for c in &cuts {
        tracing::warn!(event, path = %c.path, left = c.left, "a list of an event was cut to its cap");
    }
    cuts
}

/// EVENT with DATA as the line a subscriber gets.  An event over [`MAX_HUB_LINE`] is not dropped: its subscribers get
/// the event `too-large` with its name, its size and the limit, and read again what it announced (logged too).
pub fn event_line(event: &str, mut data: Value) -> Option<Arc<str>> {
    let truncated = cut_event(event, &mut data);
    let text = serde_json::to_string(&Event {
        event: event.into(),
        data,
        truncated,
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

    /// [14b] an event passes the one walker (`cut_event`): a list over the cap of its schema (`gateway/need-keys`'
    /// `providers` holds at most 64) arrives cut, and the envelope's `truncated` says where and how many were left out
    #[test]
    fn an_event_with_a_list_over_its_cap_arrives_cut_and_says_so() {
        let providers: Vec<String> = (0..70).map(|i| format!("p{i}")).collect();
        let line =
            event_line("gateway/need-keys", json!({"providers": providers})).expect("a line");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            v["data"]["providers"].as_array().map(Vec::len),
            Some(64),
            "{line}"
        );
        assert_eq!(
            v["truncated"],
            json!([{"path": ".providers", "left": 6}]),
            "{line}"
        );
        let whole = event_line("gateway/need-keys", json!({"providers": ["a"]})).unwrap();
        assert!(!whole.contains("truncated"), "{whole}");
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
