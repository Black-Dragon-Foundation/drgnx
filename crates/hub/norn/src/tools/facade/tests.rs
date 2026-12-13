use super::*;
use crate::tools::{outside_tools_at, tools};

fn folded(tier: ToolTier, loader: &Arc<Loader>) -> Bodies {
    fold(outside_tools_at(tier, true).into(), tier, loader)
}

/// The tool names, sorted (the order follows the bodies').
fn names(list: &Bodies) -> Vec<String> {
    let mut all: Vec<String> = list.iter().map(|t| t.name().to_owned()).collect();
    all.sort();
    all
}

#[test]
fn a_process_bridge_lists_the_start_tools_and_no_rare_tool() {
    let list = folded(ToolTier::Process, &Arc::default());
    assert_eq!(names(&list), ["code", "memory", "tools", "work"]);
}

#[test]
fn a_core_bridge_lists_work_and_no_memory() {
    let list = folded(ToolTier::Core, &Arc::default());
    assert_eq!(names(&list), ["code", "tools", "work"]);
}

#[test]
fn a_loaded_rare_tool_is_listed_with_its_ops_and_the_loader_wakes_once() {
    let loader: Arc<Loader> = Arc::default();
    assert!(loader.load("queue"));
    assert!(!loader.load("queue"));
    let list = folded(ToolTier::Process, &loader);
    assert_eq!(names(&list), ["code", "memory", "queue", "tools", "work"]);
    let queue = list.iter().find(|t| t.name() == "queue").unwrap();
    let ops = queue.input_schema()["properties"]["op"]["enum"].clone();
    assert_eq!(ops, json!(["read", "write"]));
}

#[test]
fn a_facade_checks_its_op_and_its_args_and_names_the_ops_there_are() {
    let list = folded(ToolTier::Process, &Arc::default());
    let work = list.iter().find(|t| t.name() == "work").unwrap();
    let e = work.check(&json!({"op": "nope"})).unwrap_err();
    assert_eq!(e.path, "op");
    assert!(e.message.contains("no op nope"), "{}", e.message);
    let e = work.check(&json!({"op": "task", "extra": 1})).unwrap_err();
    assert_eq!(e.path, "extra");
    let e = work.check(&json!([])).unwrap_err();
    assert_eq!(e.path, "arguments");
}

#[test]
fn a_core_bridge_is_refused_an_op_of_a_higher_tier_with_its_tier() {
    let list = folded(ToolTier::Core, &Arc::default());
    let work = list.iter().find(|t| t.name() == "work").unwrap();
    let e = work.check(&json!({"op": "plan_write"})).unwrap_err();
    assert!(e.message.contains("process tier"), "{}", e.message);
}

#[test]
fn the_start_list_is_small_and_every_description_fits() {
    let list = folded(ToolTier::Process, &Arc::default());
    let before: usize = tools()
        .iter()
        .map(|t| t.description().len() + t.input_schema().to_string().len())
        .sum();
    let after: usize = list
        .iter()
        .map(|t| t.description().len() + t.input_schema().to_string().len())
        .sum();
    assert!(after < 10_240, "{after} bytes");
    assert!(after * 5 < before, "{after} of {before}");
    for t in list.iter() {
        assert!(
            t.description().len() <= 160,
            "{}: {}",
            t.name(),
            t.description()
        );
    }
}

#[test]
fn tools_help_shows_the_args_of_an_op() {
    let list = folded(ToolTier::Process, &Arc::default());
    let tools_tool = list.iter().find(|t| t.name() == "tools").unwrap();
    assert!(tools_tool.check(&json!({"op": "help"})).is_err());
    assert!(
        tools_tool
            .check(&json!({"op": "help", "args": {"tool": "work", "op": "task"}}))
            .is_ok()
    );
    assert!(
        tools_tool
            .check(&json!({"op": "load", "args": {"tool": "work"}}))
            .is_err()
    );
}
