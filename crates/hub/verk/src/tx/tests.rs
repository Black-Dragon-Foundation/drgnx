//! The `tx` tool's call: the op and the arguments are checked before the hub is asked, the schema lists the ops, and the table
//! has one row for each.
//!
//! test-pattern: pure (A). A call in, the check's answer out.

use super::*;
use serde_json::json;

#[test]
fn a_call_names_one_of_the_ops_and_an_object_of_arguments() {
    let t = Tx;
    assert!(
        t.check(&json!({"op": "commit", "args": {"token": "t"}}))
            .is_ok()
    );
    assert!(t.check(&json!({"op": "status"})).is_ok());
    for (call, path) in [
        (json!({}), "op"),
        (json!({"op": "push"}), "op"),
        (json!({"op": "check", "args": 3}), "args"),
        (json!({"op": "check", "root": "/"}), "root"),
        (json!("check"), "arguments"),
    ] {
        let e = t.check(&call).unwrap_err();
        assert_eq!(e.path, path, "{call}");
    }
}

#[test]
fn the_schema_lists_every_op_and_the_description_names_each() {
    let t = Tx;
    let schema = t.input_schema();
    let listed: Vec<&str> = schema["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(listed, crate::change::with_help(&OPS));
    for op in OPS {
        assert!(t.description().contains(op), "{op}");
    }
    assert!(t.description().len() <= 160, "{}", t.description().len());
}

#[test]
fn the_ops_are_the_tx_rows_of_the_table() {
    let rows: Vec<&str> = crate::table::TOOL_TABLE
        .iter()
        .filter(|r| r.tool == "tx")
        .map(|r| r.op)
        .collect();
    assert_eq!(rows, OPS);
}
