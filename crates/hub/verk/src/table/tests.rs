//! The tool table is the one owner of tier and rule: every served tool has one row, the tiers and the hub-only list are
//! its rows, and the guide's table is its rows; the conformance cases that count a session's list count the table's.
//!
//! test-pattern: pure (A). The table and the built tool lists in, the names compared.

use super::*;
use crate::{
    BRIDGE_TOOLS, Ctx, ToolSets, hub_only_tools, records, session_tools, tools, tools_for_tier,
};
use norn::matrix::Role;
use std::collections::BTreeSet;

fn names(v: Vec<Box<dyn mimir::Tool<Ctx>>>) -> Vec<String> {
    v.iter().map(|t| t.name().to_owned()).collect()
}

/// Every tool the hub serves: today's list, the outside pool and each role's session list.
fn served() -> BTreeSet<String> {
    let mut all: BTreeSet<String> = names(tools()).into_iter().collect();
    all.extend(names(records::outside_pool()));
    let sets = ToolSets {
        tracker: true,
        debug: true,
    };
    for role in [Role::Worker, Role::Manager, Role::Chat] {
        all.extend(names(session_tools(sets, role)));
    }
    all
}

#[test]
fn every_served_tool_has_one_row() {
    let served = served();
    for n in &served {
        let rows = TOOL_TABLE.iter().filter(|r| r.name == n).count();
        // a body that serves many ops (`code`) has one row for each of its ops, and no other body does
        let ops = match n.as_str() {
            "code" => Some(crate::code::OPS.len()),
            "change" => Some(crate::change::OPS.len()),
            "tx" => Some(crate::tx::OPS.len()),
            "task_read" => Some(4),
            "task_write" => Some(12),
            "graph_read" => Some(5),
            _ => None,
        };
        if let Some(ops) = ops {
            assert_eq!(rows, ops, "{n} has {rows} rows");
        } else {
            assert_eq!(rows, 1, "{n} has {rows} rows");
        }
        assert!(!BRIDGE_TOOLS.contains(&n.as_str()), "{n} is the bridge's");
    }
    for r in TOOL_TABLE {
        assert!(
            served.contains(r.name),
            "{} has a row and is no tool",
            r.name
        );
        assert!(!r.why.is_empty(), "{} says no why", r.name);
    }
    let bodies: BTreeSet<&str> = TOOL_TABLE.iter().map(|r| r.name).collect();
    assert_eq!(bodies.len(), served.len());
}

#[test]
fn the_tiers_are_the_tables_rows() {
    for tier in [ToolTier::Core, ToolTier::Process, ToolTier::Full] {
        let want: Vec<String> = TOOL_TABLE
            .iter()
            .filter(|r| {
                r.tier.is_some_and(|t| match tier {
                    ToolTier::Core => t == ToolTier::Core,
                    ToolTier::Process => t != ToolTier::Full,
                    ToolTier::Full => true,
                })
            })
            .map(|r| r.name.to_owned())
            .fold(Vec::new(), |mut v: Vec<String>, n| {
                if !v.contains(&n) {
                    v.push(n);
                }
                v
            });
        assert!(!want.is_empty(), "{tier:?} has no row");
        assert_eq!(tools_for_tier(tier), want, "{tier:?}");
    }
    // the core tier is today's list, whatever its order
    let mut core = tools_for_tier(ToolTier::Core);
    let mut today = names(tools());
    core.sort();
    today.sort();
    assert_eq!(core, today);
}

#[test]
fn an_op_above_the_callers_tier_is_refused_with_its_tier() {
    let e = op_at(ToolTier::Core, "work", "plan_write")
        .unwrap_err()
        .to_string();
    assert!(e.contains("plan_write") && e.contains("process"), "{e}");
    let e = op_at(ToolTier::Process, "debug", "probe")
        .unwrap_err()
        .to_string();
    assert!(e.contains("probe") && e.contains("full"), "{e}");
    let row = op_at(ToolTier::Process, "work", "plan_write").unwrap();
    assert_eq!(row.name, "plan_write");
    assert_eq!(row.writes, Writes::BoundNotChat);
}

#[test]
fn an_op_the_tool_lacks_is_refused_with_the_ops_there_are() {
    let e = op_at(ToolTier::Full, "work", "no_such_op")
        .unwrap_err()
        .to_string();
    assert!(e.contains("no_such_op") && e.contains("plan_write"), "{e}");
    assert!(op_row("work", "").is_none(), "an empty op names no row");
    assert!(
        op_row("job_start", "").is_none(),
        "a hub-only tool has no op"
    );
}

#[test]
fn each_op_has_one_row_and_a_core_caller_has_the_core_ops_only() {
    for r in TOOL_TABLE.iter().filter(|r| !r.op.is_empty()) {
        let same = TOOL_TABLE
            .iter()
            .filter(|x| x.tool == r.tool && x.op == r.op)
            .count();
        assert_eq!(same, 1, "{} op {} has {same} rows", r.tool, r.op);
    }
    let core = ops_at(ToolTier::Core, "work");
    assert!(
        core.contains(&"task_claim") && core.contains(&"hello"),
        "{core:?}"
    );
    assert!(
        !core.contains(&"plan_write") && !core.contains(&"dispatch"),
        "{core:?}"
    );
    assert!(ops_at(ToolTier::Process, "memory").contains(&"recall"));
    assert!(ops_at(ToolTier::Core, "memory").is_empty());
    assert!(ops_at(ToolTier::Core, "debug").is_empty());
    // a higher tier has every tool of a lower one
    let (core, process) = (tools_at(ToolTier::Core), tools_at(ToolTier::Process));
    assert!(core.iter().all(|t| process.contains(t)));
    assert!(core.len() < process.len());
}

#[test]
fn the_loop_records_are_bound_not_chat_until_the_setting_makes_them_the_managers() {
    for n in LOOP_RECORDS {
        assert_eq!(row_of(n).unwrap().writes, Writes::BoundNotChat, "{n}");
    }
}

#[test]
fn the_hub_only_list_is_the_rows_without_a_tier() {
    let rows: Vec<&str> = TOOL_TABLE
        .iter()
        .filter(|r| r.tier.is_none())
        .map(|r| r.name)
        .collect();
    assert!(rows.contains(&"job_start") && rows.contains(&"merge"));
    assert_eq!(tierless(), rows);
    // the session test's list: the rows without a tier that are no role's own
    let own: BTreeSet<String> = names(crate::manager_tools())
        .into_iter()
        .chain(names(crate::pair_tools()))
        .collect();
    let want: Vec<&str> = rows.into_iter().filter(|n| !own.contains(*n)).collect();
    assert_eq!(hub_only_tools(), want);
}

/// The guide's table (`docs/guide/outside-agents.md`, the rows between its two markers): one line per row with the
/// name, the tier and the rule; no line names a tool that has no row.
#[test]
fn the_guide_table_is_the_tool_table() {
    let guide = include_str!("../../../../../docs/guide/outside-agents.md");
    let start = guide
        .find("<!-- tool table -->")
        .expect("the guide has the tool table's start marker");
    let end = guide
        .find("<!-- end tool table -->")
        .expect("the guide has the tool table's end marker");
    let table = &guide[start..end];
    let lines: Vec<&str> = table.lines().filter(|l| l.starts_with("| `")).collect();
    for r in TOOL_TABLE {
        let tier = match r.tier {
            Some(ToolTier::Core) => "core",
            Some(ToolTier::Process) => "process",
            Some(ToolTier::Full) => "full",
            None => "hub",
        };
        let want = format!("| `{}` | {tier} | {} |", r.name, r.writes.word());
        assert!(
            lines.iter().any(|l| l.starts_with(&want)),
            "the guide has no line {want}"
        );
    }
    assert_eq!(
        lines.len(),
        TOOL_TABLE.len(),
        "the guide names a tool with no row"
    );
}

#[test]
fn every_tool_has_one_mark_and_its_ops_agree() {
    let tools: BTreeSet<&str> = TOOL_TABLE.iter().map(|r| r.tool).collect();
    for t in &tools {
        let marks: BTreeSet<&str> = TOOL_TABLE
            .iter()
            .filter(|r| r.tool == *t)
            .map(|r| r.result().word())
            .collect();
        assert_eq!(marks.len(), 1, "{t}: its ops disagree {marks:?}");
    }
    for (tool, mark) in [
        ("code", ResultMark::Disposable),
        ("work", ResultMark::Keep),
        ("memory", ResultMark::Keep),
        ("hub", ResultMark::Keep),
    ] {
        assert_eq!(result_mark(tool), mark, "{tool}");
    }
    assert_eq!(result_mark("tx"), ResultMark::Keep);
    assert_eq!(result_mark("tools"), ResultMark::Disposable);
}
