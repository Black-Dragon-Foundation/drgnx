//! The surface is the one answer to "what does this caller have": the tests compare callers with each other and with the
//! table, never with a count or a list written here.

use super::*;
use crate::table::TOOL_TABLE;

const TIERS: [ToolTier; 3] = [ToolTier::Core, ToolTier::Process, ToolTier::Full];
const ROLES: [Role; 3] = [Role::Worker, Role::Manager, Role::Chat];

/// Every caller the hub serves, in every state that changes its list.
fn callers() -> Vec<Caller> {
    let mut all = vec![Caller::unbound()];
    for tier in TIERS {
        for debug in [false, true] {
            all.push(Caller::bound(tier, debug));
        }
    }
    for role in ROLES {
        for tracker in [false, true] {
            for debug in [false, true] {
                all.push(Caller::hub(role, ToolSets { tracker, debug }));
            }
        }
    }
    all
}

fn ops_of(s: &Surface, tool: &str) -> Vec<&'static str> {
    s.tool(tool)
        .map(|t| t.ops.iter().map(|o| o.op).collect())
        .unwrap_or_default()
}

fn listed_names(s: &Surface) -> Vec<String> {
    s.listed().iter().map(|t| t.name.clone()).collect()
}

/// A lower tier is served a part of a higher tier: the tools and the ops of core are those of process, and process's
/// those of full.
#[test]
fn a_tier_is_a_part_of_the_next() {
    for debug in [false, true] {
        let [core, process, full] = TIERS.map(|t| Surface::of(&Caller::bound(t, debug)));
        for (low, high) in [(&core, &process), (&process, &full)] {
            for t in low.tools() {
                let up = high
                    .tool(&t.name)
                    .unwrap_or_else(|| panic!("{} is lost going up a tier", t.name));
                for o in &t.ops {
                    assert!(
                        up.ops.contains(o),
                        "{} op {} is lost going up a tier",
                        t.name,
                        o.op
                    );
                }
            }
        }
        assert_ne!(
            core.tools(),
            process.tools(),
            "a tier that serves what the lower one does"
        );
    }
}

/// The role changes what a call may do, never the list of a bound outside agent; a hub session's role adds its own tools
/// to the worker's and takes none away.
#[test]
fn a_role_adds_its_own_tools_and_takes_none() {
    let sets = ToolSets::default();
    let worker = Surface::of(&Caller::hub(Role::Worker, sets));
    for role in [Role::Manager, Role::Chat] {
        let own = Surface::of(&Caller::hub(role, sets));
        for t in worker.tools() {
            assert!(own.tool(&t.name).is_some(), "{role:?} lacks {}", t.name);
        }
        assert_ne!(
            own.tools(),
            worker.tools(),
            "{role:?} has no tool of its own"
        );
    }
    let mut bound = Caller::bound(ToolTier::Process, false);
    let before = Surface::of(&bound);
    for role in ROLES {
        bound.role = role;
        assert_eq!(Surface::of(&bound), before, "{role:?} changed a bound list");
    }
}

/// The rare tools are served from the start and listed only once loaded; loading one lists it and changes nothing else.
#[test]
fn a_rare_tool_is_listed_once_loaded() {
    for caller in callers() {
        let base = Surface::of(&caller);
        for rare in RARE {
            let served = base.tool(rare);
            assert!(
                served.is_none_or(|t| !t.listed),
                "{rare} is listed before it is loaded ({caller:?})"
            );
            let loaded = Surface::of(&caller.clone().with_loaded([rare.to_owned()].into()));
            let now = loaded.tool(rare);
            assert_eq!(
                now.is_some_and(|t| t.listed),
                served.is_some(),
                "{rare}: loading lists exactly the tools the caller is served ({caller:?})"
            );
            let others = |s: &Surface| -> Vec<String> {
                listed_names(s).into_iter().filter(|n| n != rare).collect()
            };
            assert_eq!(others(&loaded), others(&base));
        }
    }
}

/// `tools` is listed to every caller, and the tools of the list are in the table or are the tools of the hub's own.
#[test]
fn every_caller_lists_tools_and_help_for_them() {
    for caller in callers() {
        let s = Surface::of(&caller);
        assert!(listed_names(&s).iter().any(|n| n == "tools"), "{caller:?}");
        let ops = ops_of(&s, "tools");
        assert_eq!(ops, TOOLS_OPS, "{caller:?}");
    }
}

/// Every op the surface has resolves to the row the table has for it; every op the table has and the surface has not is
/// refused, and the refusal is of one kind for one cause.
#[test]
fn the_surface_and_the_table_agree_on_every_op() {
    for caller in callers() {
        let s = Surface::of(&caller);
        for row in TOOL_TABLE.iter().filter(|r| !r.op.is_empty()) {
            let served = s
                .tool(row.tool)
                .is_some_and(|t| t.listed && t.ops.iter().any(|o| o.op == row.op));
            match s.resolve(row.tool, row.op) {
                Ok(r) => {
                    assert!(served, "{} resolves but is not an op ({caller:?})", row.op);
                    assert_eq!((r.body, r.writes), (row.name, row.writes));
                }
                Err(e) => {
                    assert!(!served, "{} is an op and is refused: {e}", row.op);
                    assert_ne!(e.why, Why::NoSuchTool, "{}: the table has it", row.op);
                    assert_ne!(e.why, Why::NoSuchOp, "{}: the table has it", row.op);
                }
            }
        }
    }
}

/// An op a tier lacks is refused with the op's tier; one the tier has but the caller is not served now is refused as not
/// served; the words say what to call.
#[test]
fn a_refusal_has_one_cause_and_one_text() {
    let core = Surface::of(&Caller::bound(ToolTier::Core, false));
    let full = Surface::of(&Caller::bound(ToolTier::Full, false));
    // an op of the process tier, asked of a core bridge
    let row = TOOL_TABLE
        .iter()
        .find(|r| r.tier == Some(ToolTier::Process) && !r.op.is_empty() && r.tool != r.name)
        .expect("the table has a process op");
    let e = core.resolve(row.tool, row.op).unwrap_err();
    assert_eq!(e.why, Why::Tier(Some(ToolTier::Process)));
    assert_eq!(e.call(), call_text(row.tool, row.op));
    let text = e.to_string();
    assert!(text.contains(row.op) && text.contains("process"), "{text}");
    // the debugger's ops: the full tier has them, and a folder with nothing to debug is not served them now
    let debug = TOOL_TABLE
        .iter()
        .find(|r| r.tool == "debug" && r.tier == Some(ToolTier::Full))
        .expect("the table has a debug op");
    let e = full.resolve(debug.tool, debug.op).unwrap_err();
    assert_eq!(e.why, Why::NotServedNow);
    assert!(e.to_string().contains("not served"), "{e}");
    // a name the table has not
    let e = full.resolve("nope", "x").unwrap_err();
    assert_eq!(e.why, Why::NoSuchTool);
    let tool = TOOL_TABLE.iter().find(|r| r.tool == "work").unwrap().tool;
    let e = full.resolve(tool, "nope").unwrap_err();
    assert_eq!(e.why, Why::NoSuchOp);
    assert!(
        e.use_instead
            .as_deref()
            .is_some_and(|u| u.contains("hello"))
    );
    assert_eq!(
        e.to_string(),
        format!(
            "{}: work has no op nope; its ops are {}",
            call_text("work", "nope"),
            e.use_instead.as_deref().unwrap_or_default()
        )
    );
    // every refusal has a text that names the call and a code
    for e in [
        core.resolve(row.tool, row.op).unwrap_err(),
        full.resolve("nope", "x").unwrap_err(),
    ] {
        // a tier refusal names the op (`next is in the process tier`), the others the call as written
        let named = if matches!(e.why, Why::Tier(_)) {
            e.op.clone()
        } else {
            e.call()
        };
        assert!(e.to_string().contains(&named), "{e}");
        assert_ne!(e.code(), mimir::Code::Failed);
    }
}

/// A rare tool that is not loaded is refused with the call that loads it.
#[test]
fn an_unloaded_rare_tool_says_how_to_load_it() {
    let caller = Caller::bound(ToolTier::Process, false);
    let row = TOOL_TABLE
        .iter()
        .find(|r| r.tool == "queue" && r.tier == Some(ToolTier::Process))
        .expect("the table has a queue op");
    let e = Surface::of(&caller).resolve(row.tool, row.op).unwrap_err();
    assert_eq!(e.why, Why::NotServedNow);
    let how = e.use_instead.expect("the way to load it");
    assert!(how.contains("tools") && how.contains(row.tool), "{how}");
    let loaded = caller.with_loaded([row.tool.to_owned()].into());
    let r = Surface::of(&loaded).resolve(row.tool, row.op).unwrap();
    assert_eq!(r.body, row.name);
}

/// The words a hook or a guide uses for a call are the surface's.
#[test]
fn a_call_is_written_one_way() {
    assert_eq!(call_text("work", "plan_write"), "work op=plan_write");
    assert_eq!(call_text("hub", ""), "hub");
    for row in TOOL_TABLE {
        assert_eq!(call_text(row.tool, row.op), row.served_as());
    }
}

/// The bodies a caller is made of are the bodies its surface names: no op without a body, no body the table does not
/// know unnamed by a tool.
#[test]
fn the_surface_has_a_body_for_every_op() {
    for caller in callers() {
        let bodies: Vec<String> = bodies_for(&caller)
            .iter()
            .map(|b| b.name().to_owned())
            .collect();
        let s = Surface::of(&caller);
        // `tools` and `hub` run themselves: no body of the hub's
        for t in s
            .tools()
            .iter()
            .filter(|t| t.name != "tools" && t.name != "hub")
        {
            for o in &t.ops {
                assert!(
                    bodies.iter().any(|b| b == o.body),
                    "{}: no body {} ({caller:?})",
                    call_text(&t.name, o.op),
                    o.body
                );
            }
        }
    }
}

/// Task 32: the manager's nine are listed to a bridge bound as a manager (with the setting on), and to no other outside
/// bridge, at every tier; the others are refused with the one text that says who has them; a role change moves the list.
#[test]
fn only_a_manager_binding_is_served_the_managers_nine() {
    use crate::MANAGER_TOOLS;
    for tier in TIERS {
        let worker = Caller::bound(tier, false);
        let manager = worker.clone().with_manager(true);
        let names = |c: &Caller| -> Vec<String> {
            bodies_for(c).iter().map(|b| b.name().to_owned()).collect()
        };
        let (w, m) = (names(&worker), names(&manager));
        for n in MANAGER_TOOLS {
            assert!(
                !w.iter().any(|x| x == n),
                "{n} to a worker binding at {tier:?}"
            );
            assert!(
                m.iter().any(|x| x == n),
                "{n} not to a manager binding at {tier:?}"
            );
        }
        assert_eq!(m.len(), w.len() + MANAGER_TOOLS.len(), "{tier:?}");
        let e = Surface::of(&worker)
            .refuse("agent_start", "")
            .expect("a refusal");
        assert_eq!(e.why, Why::ManagerOnly);
        assert!(e.to_string().contains("agents.outside-manager"), "{e}");
        assert_eq!(Surface::of(&manager).refuse("agent_start", ""), None);
        assert_ne!(
            Surface::of(&worker),
            Surface::of(&manager),
            "a role change moves the surface"
        );
    }
    // an unbound bridge never has them
    let unbound = Caller::unbound();
    assert!(
        !bodies_for(&unbound)
            .iter()
            .any(|b| MANAGER_TOOLS.contains(&b.name()))
    );
}

/// The loaded set has one writer, and adding twice says it was there.
#[test]
fn loading_twice_is_idempotent() {
    let l = Loaded::default();
    assert!(l.add("queue"));
    assert!(!l.add("queue"));
    assert_eq!(l.now().len(), 1);
}

/// The notice of a moved decision log and the first prompt of a task name the read by [`call_of`]: every session the
/// hub starts has that tool in its list and that op in it, and no description or argument of a tool it is served names
/// a tool by a body's name, which no list has.
#[test]
fn a_text_names_the_read_of_the_decisions_as_every_session_has_it() {
    let row = table::row_of("read_decisions").expect("the row");
    assert_eq!(call_of("read_decisions"), call_text(row.tool, row.op));
    assert_ne!(call_of("read_decisions"), "read_decisions");
    for role in ROLES {
        for tracker in [false, true] {
            let surface = Surface::of(&Caller::hub(
                role,
                ToolSets {
                    tracker,
                    debug: false,
                },
            ));
            assert!(
                listed_names(&surface).contains(&row.tool.to_owned()),
                "{role:?}: {} is not listed",
                row.tool
            );
            assert!(surface.resolve(row.tool, row.op).is_ok(), "{role:?}");
        }
    }
    let bodies: Vec<&str> = TOOL_TABLE
        .iter()
        .filter(|r| r.name != r.tool && r.name.contains('_'))
        .map(|r| r.name)
        .collect();
    let mut named = Vec::new();
    for caller in callers() {
        for body in bodies_for(&caller) {
            let said = format!("{} {}", body.description(), body.input_schema());
            let words: BTreeSet<&str> = said
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '='))
                .collect();
            named.extend(
                bodies
                    .iter()
                    .filter(|b| words.contains(**b))
                    .map(|b| format!("{} names {b}", body.name())),
            );
        }
    }
    named.sort();
    named.dedup();
    assert_eq!(named, Vec::<String>::new());
}
