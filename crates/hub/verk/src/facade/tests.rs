//! The renderer lists what the surface lists and runs what the surface resolves; it decides nothing itself.

use super::*;
use crate::surface::{Caller, bodies_for};
use crate::{ToolTier, tools};

/// The list CALLER is served with its LOADED rare tools, and the surface it is made from.
fn rendered(caller: &Caller, loaded: &Arc<Loaded>) -> (Arc<Surface>, Bodies) {
    let surface = Arc::new(Surface::of(&caller.clone().with_loaded(loaded.now())));
    let bodies: Bodies = bodies_for(caller).into();
    let list = render(&surface, bodies, loaded);
    (surface, list)
}

/// The tool names, sorted (the order follows the surface's).
fn names(list: &Bodies) -> Vec<String> {
    let mut all: Vec<String> = list.iter().map(|t| t.name().to_owned()).collect();
    all.sort();
    all
}

/// The names of the tools the surface lists and the hub renders (the bridge's own `hub` tool is the bridge's).
fn listed(surface: &Surface) -> Vec<String> {
    let mut all: Vec<String> = surface
        .listed()
        .iter()
        .map(|t| t.name.clone())
        .filter(|n| n != "hub")
        .collect();
    all.sort();
    all
}

#[test]
fn the_list_is_the_tools_the_surface_lists() {
    for tier in [ToolTier::Core, ToolTier::Process, ToolTier::Full] {
        let caller = Caller::bound(tier, true);
        let (surface, list) = rendered(&caller, &Arc::default());
        assert_eq!(names(&list), listed(&surface), "{tier:?}");
    }
}

#[test]
fn a_loaded_rare_tool_is_listed_with_the_ops_the_surface_has() {
    let loaded: Arc<Loaded> = Arc::default();
    let caller = Caller::bound(ToolTier::Process, false);
    let (before, list) = rendered(&caller, &loaded);
    assert!(before.tool("queue").is_some_and(|t| !t.listed));
    assert!(!names(&list).contains(&"queue".to_owned()));
    assert!(loaded.add("queue"));
    assert!(!loaded.add("queue"));
    let (surface, list) = rendered(&caller, &loaded);
    assert_eq!(names(&list), listed(&surface));
    let queue = list.iter().find(|t| t.name() == "queue").unwrap();
    let ops: Vec<&str> = surface
        .tool("queue")
        .unwrap()
        .ops
        .iter()
        .map(|o| o.op)
        .collect();
    let mut offered = ops;
    offered.push("help");
    assert_eq!(
        queue.input_schema()["properties"]["op"]["enum"],
        json!(offered)
    );
}

#[test]
fn a_facade_checks_its_op_and_its_args_and_names_the_ops_there_are() {
    let (_, list) = rendered(&Caller::bound(ToolTier::Process, false), &Arc::default());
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
    let (_, list) = rendered(&Caller::bound(ToolTier::Core, false), &Arc::default());
    let work = list.iter().find(|t| t.name() == "work").unwrap();
    let e = work.check(&json!({"op": "plan_write"})).unwrap_err();
    assert!(e.message.contains("process tier"), "{}", e.message);
}

/// The start list of a process bridge is a small part of what the bodies would cost, and each description is short.
#[test]
fn the_start_list_is_small_and_every_description_fits() {
    let (_, list) = rendered(&Caller::bound(ToolTier::Process, false), &Arc::default());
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
    // `code` is no facade: its description is the one an agent reads first (the list of its ops and the rules of use)
    for t in list.iter().filter(|t| t.name() != "code") {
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
    let (_, list) = rendered(&Caller::bound(ToolTier::Process, false), &Arc::default());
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

#[test]
fn a_code_answer_is_marked_disposable_and_a_work_answer_keep() {
    let meta_of = |r: ToolResult| match r {
        ToolResult::Rich { meta, .. } => meta.unwrap()[table::RESULT_META].clone(),
        _ => panic!("the answer is not marked"),
    };
    assert_eq!(meta_of(marked("code", ok("a"))), json!("disposable"));
    assert_eq!(meta_of(marked("work", ok("a"))), json!("keep"));
    // a Rich answer keeps its own meta and gets the mark besides
    let rich = ToolResult::Rich {
        text: "t".into(),
        structured: None,
        content: Vec::new(),
        meta: Some(json!({"own": 1})),
    };
    let ToolResult::Rich { meta, .. } = marked("memory", rich) else {
        panic!("rich in, rich out")
    };
    assert_eq!(
        meta.unwrap(),
        json!({"own": 1, (table::RESULT_META): "keep"})
    );
    // an error stays an error with no mark
    assert!(matches!(
        marked("code", ToolResult::Err(mimir::Fail::refused("no"))),
        ToolResult::Err(_)
    ));
}

/// The limit of Claude Code for the description of a tool it loads at the start, and for a server's `instructions`.
const LOADED_LIMIT: usize = 4096;

#[test]
fn code_change_and_tx_alone_load_at_the_start_and_fit_in_the_limit() {
    let (_, list) = rendered(&Caller::bound(ToolTier::Process, false), &Arc::default());
    let mut marked: Vec<&str> = Vec::new();
    let mut bytes = 0;
    for t in list.iter().filter(|t| t.always_load()) {
        marked.push(t.name());
        let len = t.description().chars().count();
        assert!(len <= LOADED_LIMIT, "{}: {len} characters", t.name());
        bytes += len + t.input_schema().to_string().len() + t.name().len();
    }
    marked.sort_unstable();
    assert_eq!(marked, ["change", "code", "tx"]);
    assert!(mimir::server::INSTRUCTIONS.chars().count() <= LOADED_LIMIT);
    // about 3 bytes a token at worst: the three add less than 6,000 tokens (the plan's stop)
    assert!(bytes < 6000 * 3, "{bytes} bytes");
}

/// `op=help` with `{op}` is the help of that op, on a facade, a workbench tool and `code` alike.
#[test]
fn op_help_takes_the_name_of_one_op() {
    let (_, list) = rendered(&Caller::bound(ToolTier::Process, false), &Arc::default());
    for (tool, op) in [("work", "note"), ("change", "edit"), ("code", "read")] {
        let t = list.iter().find(|t| t.name() == tool).unwrap();
        let asked = t.check(&json!({"op": "help", "args": {"op": op}}));
        assert!(asked.is_ok(), "{tool}: {asked:?}");
        let wrong = t.check(&json!({"op": "help", "args": {"op": "nope"}}));
        assert_eq!(
            wrong.map_err(|e| e.path),
            Err("args.op".to_owned()),
            "{tool}"
        );
    }
}
