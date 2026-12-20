//! The `code` tool's call: the op and the arguments are checked before the hub is asked.
//!
//! test-pattern: pure (A). A call in, the check's answer out.

use super::*;
use serde_json::json;

#[test]
fn a_call_names_one_of_the_ops_and_an_object_of_arguments() {
    let t = Code;
    assert!(
        t.check(&json!({"op": "search", "args": {"query": "x"}}))
            .is_ok()
    );
    assert!(t.check(&json!({"op": "outline"})).is_ok());
    for (call, path) in [
        (json!({}), "op"),
        (json!({"op": "delete"}), "op"),
        (json!({"op": "search", "args": "x"}), "args"),
        (json!({"op": "search", "root": "/"}), "root"),
        (json!("search"), "arguments"),
    ] {
        let e = t.check(&call).unwrap_err();
        assert_eq!(e.path, path, "{call}");
    }
}

#[test]
fn the_schema_lists_every_op_and_the_description_names_each() {
    let t = Code;
    let schema = t.input_schema();
    let listed: Vec<&str> = schema["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(listed, OPS);
    for op in OPS {
        assert!(t.description().contains(op), "{op}");
    }
}

/// B1. The description is what a deferred-tool search matches and what the agent reads first: one line for each op with
/// its main arguments, and the rules that make the tool pay (worktree, search before grep, read the range).
#[test]
fn the_description_says_what_each_op_takes_and_the_rules_of_use() {
    let d = Code.description().to_owned();
    for op in OPS {
        assert!(
            d.lines().any(|l| l.starts_with(&format!("- {op}: "))),
            "no line for {op}: {d}"
        );
    }
    for word in ["worktree", "grep", "Read", "args"] {
        assert!(d.contains(word), "{word}: {d}");
    }
    assert!(d.len() >= 600 && d.len() <= 2500, "{}", d.len());
    // the schema's `args` text points at the ops' arguments too
    let schema = Code.input_schema();
    let args = schema["properties"]["args"]["description"]
        .as_str()
        .unwrap();
    assert!(args.contains("worktree") && args.contains("path"), "{args}");
}

#[test]
fn the_ops_are_the_code_rows_of_the_table() {
    let rows: Vec<&str> = crate::tools::table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == "code")
        .map(|r| r.op)
        .collect();
    assert_eq!(rows, OPS);
}
