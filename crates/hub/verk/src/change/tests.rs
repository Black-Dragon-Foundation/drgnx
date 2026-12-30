//! The `change` tool's call: the op and the arguments are checked before the hub is asked, the schema lists the ops, and the
//! table has one row for each.
//!
//! test-pattern: pure (A). A call in, the check's answer out.

use super::*;
use serde_json::json;

#[test]
fn a_call_names_one_of_the_ops_and_an_object_of_arguments() {
    let t = Change;
    assert!(
        t.check(&json!({"op": "edit", "args": {"changes": []}}))
            .is_ok()
    );
    assert!(t.check(&json!({"op": "patch"})).is_ok());
    for (call, path) in [
        (json!({}), "op"),
        (json!({"op": "shift"}), "op"),
        (json!({"op": "edit", "args": "x"}), "args"),
        (json!({"op": "edit", "root": "/"}), "root"),
        (json!("edit"), "arguments"),
    ] {
        let e = t.check(&call).unwrap_err();
        assert_eq!(e.path, path, "{call}");
    }
}

#[test]
fn the_schema_lists_every_op_and_the_description_names_each() {
    let t = Change;
    let schema = t.input_schema();
    let listed: Vec<&str> = schema["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(listed, with_help(&OPS));
    for op in OPS {
        assert!(t.description().contains(op), "{op}");
    }
    assert!(t.description().len() <= 160, "{}", t.description().len());
}

#[test]
fn a_key_that_the_op_does_not_take_is_refused_with_the_keys_it_takes() {
    let e = Change
        .check(&json!({"op": "patch", "args": {"changes": []}}))
        .unwrap_err();
    assert_eq!(
        (e.path.as_str(), e.message.as_str()),
        (
            "args.changes",
            "unknown key: op=patch takes patch, commit, message, token, worktree"
        )
    );
}

#[test]
fn every_op_of_the_tools_has_its_arguments() {
    for row in crate::table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == "change" || r.tool == "tx")
    {
        assert!(
            OpArgs::of(row.tool, row.op).is_some(),
            "{}",
            row.served_as()
        );
    }
}

#[test]
fn the_ops_are_the_change_rows_of_the_table() {
    let rows: Vec<&str> = crate::table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == "change")
        .map(|r| r.op)
        .collect();
    assert_eq!(rows, OPS);
}

fn help_text(tool: &str, ops: &[&str], only: Option<&str>) -> String {
    match help_of(tool, ops, only) {
        ToolResult::Ok { text, .. } => text,
        _ => panic!("help answers no text"),
    }
}

/// `def` has a form of its own: help says each form with an example, for each op that takes it.
#[test]
fn help_says_the_forms_that_def_takes() {
    for op in ["rename", "signature", "move"] {
        let text = help_text("change", &OPS, Some(op));
        assert!(
            text.contains("H:src/a.rs#") && text.contains("src/a.rs:12@"),
            "{op}: {text}"
        );
    }
}

/// A `search` handle with a `#name` is taken only when that name is the definition's: help says so.
#[test]
fn help_says_that_the_name_of_a_search_handle_must_be_the_definitions() {
    for op in ["rename", "signature", "move"] {
        let text = help_text("change", &OPS, Some(op));
        assert!(text.contains("and its #name"), "{op}: {text}");
    }
}

/// An agent that is told to run no checks must not take `tx check` for a build.
#[test]
fn help_of_tx_says_that_check_runs_no_build() {
    let text = help_text("tx", &crate::tx::OPS, None);
    assert!(text.contains("runs no build"), "{text}");
}

/// `tx check` also runs the user's two commands: help names both settings.
#[test]
fn help_of_tx_names_the_commands_that_check_runs() {
    let text = help_text("tx", &crate::tx::OPS, None);
    assert!(
        text.contains("workbench.format-command") && text.contains("workbench.file-rules-command"),
        "{text}"
    );
}
