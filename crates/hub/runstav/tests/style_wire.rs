//! The wire shapes of the writing style: `config/style`'s answer, and the `style` of `agents/start` and of the snapshot.
//! test-pattern: pure (D): serde round trips of the wire types.

use runstav::methods::agents::{SessionStyle, StartParams};
use runstav::methods::config::{StyleAnswer, StyleParams};
use serde_json::json;

// [D] pure: a style's answer has its name and text; with no style it is an empty object (the editor adds no text)
#[test]
fn the_style_answer_is_empty_when_there_is_no_style() {
    let some = StyleAnswer {
        name: Some("ste100".into()),
        text: Some("Write plain words.".into()),
    };
    assert_eq!(
        serde_json::to_value(&some).unwrap(),
        json!({"name": "ste100", "text": "Write plain words."})
    );
    assert_eq!(
        serde_json::to_value(StyleAnswer::default()).unwrap(),
        json!({})
    );
    let p: StyleParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(p, StyleParams::default());
    assert!(serde_json::from_value::<StyleParams>(json!({"other": 1})).is_err());
}

// [D] pure: a start may carry a style name (an empty one means none); the snapshot's style says how it reached the agent
#[test]
fn a_start_carries_a_style_and_the_snapshot_reports_it() {
    let p: StartParams =
        serde_json::from_value(json!({"profile": "claude", "style": "ste100"})).unwrap();
    assert_eq!(p.style.as_ref().map(|s| s.as_str()), Some("ste100"));
    let none: StartParams = serde_json::from_value(json!({"profile": "claude"})).unwrap();
    assert!(none.style.is_none());
    let empty: StartParams =
        serde_json::from_value(json!({"profile": "claude", "style": ""})).unwrap();
    assert_eq!(empty.style.as_ref().map(|s| s.as_str()), Some(""));
    let s = SessionStyle {
        name: "ste100".into(),
        via: "meta".into(),
        subagents: false,
    };
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"name": "ste100", "via": "meta"})
    );
}
