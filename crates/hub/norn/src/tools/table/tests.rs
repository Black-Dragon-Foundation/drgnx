//! The tool table is the one owner of tier and rule: every served tool has one row, the tiers and the hub-only list are
//! its rows, and the guide's table is its rows; the conformance cases that count a session's list count the table's.
//!
//! test-pattern: pure (A). The table and the built tool lists in, the names compared.

use super::*;
use crate::matrix::Role;
use crate::tools::{
    BRIDGE_TOOLS, Ctx, ToolSets, hub_only_tools, records, session_tools, tools, tools_for_tier,
};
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
        if n == "code" {
            assert_eq!(rows, crate::tools::code::OPS.len(), "{n} has {rows} rows");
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
        core.contains(&"task_write") && core.contains(&"hello"),
        "{core:?}"
    );
    assert!(
        !core.contains(&"plan_write") && !core.contains(&"dispatch"),
        "{core:?}"
    );
    assert!(ops_at(ToolTier::Process, "memory").contains(&"recall"));
    assert!(ops_at(ToolTier::Core, "memory").is_empty());
    assert!(ops_at(ToolTier::Core, "debug").is_empty());
    assert_eq!(tools_at(ToolTier::Core), ["code", "work"]);
    assert_eq!(
        tools_at(ToolTier::Process),
        ["code", "work", "memory", "queue", "lane"]
    );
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
    let own: BTreeSet<String> = names(crate::tools::manager_tools())
        .into_iter()
        .chain(names(crate::tools::pair_tools()))
        .collect();
    let want: Vec<&str> = rows.into_iter().filter(|n| !own.contains(*n)).collect();
    assert_eq!(hub_only_tools(), want);
}

/// The guide's table (`docs/guide/outside-agents.md`, the rows between its two markers): one line per row with the
/// name, the tier and the rule; no line names a tool that has no row.
#[test]
fn the_guide_table_is_the_tool_table() {
    let guide = include_str!("../../../../../../docs/guide/outside-agents.md");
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

/// The `tools/list` answers of a conformance case (TEXT): each expected list's length, in the case's order.
fn listed_counts(text: &str) -> Vec<usize> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|step| step["json"]["result"]["tools"].as_array().map(Vec::len))
        .collect()
}

/// A worker session's list with the tracker tools ON or off, as the hub serves it (no debugger: nothing to debug).
fn session_count(tracker: bool) -> usize {
    let list = session_tools(
        ToolSets {
            tracker,
            debug: false,
        },
        Role::Worker,
    );
    // the socket lists the folded form (`work`, `memory`, `code`, `tools`, the hub-only tools as they are)
    let loader = std::sync::Arc::default();
    crate::tools::facade::fold(list.into(), ToolTier::Full, &loader).len()
}

/// The cases that count a hub session's or an outside bridge's `tools/list` expect the table's count: a tool added to a session's list (a row,
/// an area's tools) fails here, at the table, not later in a conformance run (the three cases fell behind when the
/// stream tools joined the session list).
#[test]
fn the_cases_that_count_a_sessions_tools_count_the_tables() {
    let (on, off) = (session_count(true), session_count(false));
    // the tracker tools are ops of `work`, so the folded list has the same tools with them on or off
    assert!(
        on >= off,
        "the tracker tools never take a tool from the list"
    );
    for (name, text, want) in [
        (
            "tracker-tools-on-by-default",
            include_str!(
                "../../../../../../test/conformance/mcp/tracker-tools-on-by-default.jsonl"
            ),
            vec![on],
        ),
        (
            "a-session-without-tracker-tools-lists-59",
            include_str!(
                "../../../../../../test/conformance/mcp/a-session-without-tracker-tools-lists-59.jsonl"
            ),
            vec![off],
        ),
        (
            "a-task-override-beats-the-profile",
            include_str!(
                "../../../../../../test/conformance/mcp/a-task-override-beats-the-profile.jsonl"
            ),
            vec![on, off],
        ),
    ] {
        assert_eq!(listed_counts(text), want, "mcp/{name}");
    }
    // an outside bridge's list at each tier, with the bridge's own tools (the project has nothing to debug); an unbound
    // bridge gets the core list: in the case's order, the unbound one, the manager's at full, a core and a process one
    let bridge = |tier| {
        let raw = crate::tools::outside_tools_at(tier, false);
        let loader = std::sync::Arc::default();
        crate::tools::facade::fold(raw.into(), tier, &loader).len() + BRIDGE_TOOLS.len()
    };
    let (core, process, full) = (
        bridge(ToolTier::Core),
        bridge(ToolTier::Process),
        bridge(ToolTier::Full),
    );
    // the folded list lists the rare tools (the debugger's and the conflicts') only after `tools op=load`, so the full
    // tier's start list is the process one
    assert!(core < process && process <= full, "each tier adds tools");
    assert_eq!(
        listed_counts(include_str!(
            "../../../../../../test/conformance/work/outside-roles.jsonl"
        )),
        [core, full, core, process],
        "work/outside-roles"
    );
}
