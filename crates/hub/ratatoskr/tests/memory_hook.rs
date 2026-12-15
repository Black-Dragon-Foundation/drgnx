//! The hook's memory events (`agents_kit::events`): a write of a memory file is routed to the hub, the capture asks once
//! per correction, and the session-start and prompt events print what memory says.
//!
//! test-pattern: pure (D): values in, values out.

use ratatoskr::agents_kit::events::{
    CAPTURE_ASK, capture, context_output, corrections, looks_like_memory, recalled_text, route_of,
    route_refused_output, routed_output, stop_block,
};
use ratatoskr::agents_kit::hook::Context;
use serde_json::{Value, json};

fn cx() -> Context {
    Context::default()
}

#[test]
fn a_write_and_an_edit_of_a_memory_file_are_routed_with_their_text() {
    let write = json!({"tool_name": "Write", "cwd": "/w/org",
        "tool_input": {"file_path": "kb/memory/a.md", "content": "text"}});
    let r = route_of(&write, &cx()).unwrap();
    assert_eq!(
        (r.path.as_str(), r.content.as_deref(), r.old),
        ("/w/org/kb/memory/a.md", Some("text"), None)
    );
    let edit = json!({"tool_name": "Edit", "cwd": "/w/org",
        "tool_input": {"file_path": "/w/org/kb/memory/a.md", "old_string": "x", "new_string": "y", "replace_all": true}});
    let r = route_of(&edit, &cx()).unwrap();
    assert_eq!(
        (r.old.as_deref(), r.new.as_deref(), r.replace_all),
        (Some("x"), Some("y"), true)
    );
    let multi =
        json!({"tool_name": "MultiEdit", "tool_input": {"file_path": "/w/org/kb/memory/a.md"}});
    assert!(route_of(&multi, &cx()).is_none());
    assert!(looks_like_memory("/w/org/kb/memory/a.md"));
    assert!(looks_like_memory("/w/org/docs/research/drgnx/x.md"));
    assert!(!looks_like_memory("/w/org/docs/plans/drgnx/x.md"));
    let said = routed_output("saved as memory a", "memory");
    assert!(
        said.contains("saved as memory a: memories are records; use `memory op=write` next time"),
        "{said}"
    );
    assert!(route_refused_output("it leans on context").contains("not saved: it leans on context"));
}

#[test]
fn the_capture_asks_once_per_correction() {
    let line = |t: &str| json!({"type": "user", "message": {"content": t}}).to_string();
    let t1 = [
        line("please build the thing"),
        line("no, use the slot queue"),
    ]
    .join("\n");
    assert_eq!(corrections(&t1), 1);
    let input = json!({});
    assert_eq!(capture(&input, &t1, 0), Some(1));
    // the same correction is not asked again
    assert_eq!(capture(&input, &t1, 1), None);
    let t2 = [t1.clone(), line("don't edit the mirror")].join("\n");
    assert_eq!(capture(&input, &t2, 1), Some(2));
    // the hook's own stop is quiet
    assert_eq!(capture(&json!({"stop_hook_active": true}), &t2, 0), None);
    let block: Value = serde_json::from_str(&stop_block(false, true)).unwrap();
    assert_eq!(block["reason"], CAPTURE_ASK);
}

#[test]
fn the_brief_and_the_recall_are_the_agents_context() {
    let out: Value = serde_json::from_str(&context_output("SessionStart", "Memory")).unwrap();
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert_eq!(out["hookSpecificOutput"]["additionalContext"], "Memory");
    let hits = json!([
        {"line": "never-force — never force push", "authority": "rule"},
        {"line": "old try", "authority": null},
    ]);
    let text = recalled_text(&hits).unwrap();
    assert!(
        text.contains("- never-force — never force push (rule)"),
        "{text}"
    );
    assert!(
        text.contains("(unconfirmed, from an old session)"),
        "{text}"
    );
    assert!(recalled_text(&json!([])).is_none());
}
