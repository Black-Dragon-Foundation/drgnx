//! The tests of the marks and of the rule of the caller, with the rows of the trial of 2026-12-30.
//!
//! test-pattern: property (random marks, calls, restarts and numbers used twice) and table (the trial's rows)

use proptest::prelude::*;

use super::*;

/// The ten calls of the trial: the case, the helper's id (none: the main agent), the agent type, the session.
const TRIAL: &[(&str, Option<&str>, &str, &str)] = &[
    ("main-1", None, "trial-main", "239156a6"),
    ("a-1", Some("a75e43e3f7872120e"), "trial-helper", "239156a6"),
    ("a-2", Some("a75e43e3f7872120e"), "trial-helper", "239156a6"),
    ("b-1", Some("a8004118369b95560"), "trial-helper", "239156a6"),
    ("b-2", Some("a8004118369b95560"), "trial-helper", "239156a6"),
    ("a-3", Some("a75e43e3f7872120e"), "trial-helper", "239156a6"),
    (
        "bg-1",
        Some("ae3034d3539bc4351"),
        "trial-helper",
        "239156a6",
    ),
    (
        "bg-2",
        Some("ae3034d3539bc4351"),
        "trial-helper",
        "239156a6",
    ),
    ("clear-1", None, "trial-main", "dbbb57ba"),
    (
        "bg-3",
        Some("ae3034d3539bc4351"),
        "trial-helper",
        "dbbb57ba",
    ),
];

fn mark(session: &str, agent_id: Option<&str>, agent_type: Option<&str>) -> Mark {
    Mark {
        session: session.into(),
        agent_id: agent_id.map(str::to_owned),
        agent_type: agent_type.map(str::to_owned),
    }
}

const BRIDGE: &str = "ext:claude:1-ab";

#[test]
fn the_trials_ten_calls_join_their_agents() {
    let mut marks = Marks::default();
    for (number, agent_id, agent_type, session) in TRIAL {
        let m = mark(session, *agent_id, Some(agent_type));
        assert_eq!(marks.put(BRIDGE, number, m.clone()), Put::Waiting);
        let got = marks.take(BRIDGE, number);
        assert_eq!(got.as_ref(), Some(&m), "{number}");
        let want = match agent_id {
            Some(id) => Caller::Helper {
                agent_id: (*id).into(),
                agent_type: Some((*agent_type).into()),
            },
            None => Caller::Main,
        };
        assert_eq!(
            caller_of(true, got.as_ref(), true, Some("trial-main")),
            (want, Count::Joined),
            "{number}"
        );
    }
}

#[test]
fn a_call_with_no_agent_in_its_meta_is_named_by_the_hook_alone() {
    // `_meta` of the trial has only the call number and a progress token: no agent is guessed from it
    let meta = serde_json::json!({"claudecode/toolUseId": "toolu_1", "progressToken": 1});
    let number = crate::agent_ids::number_of(Some(&meta));
    assert_eq!(number.as_deref(), Some("toolu_1"));
    assert_eq!(Marks::default().take(BRIDGE, "toolu_1"), None);
    assert_eq!(
        caller_of(true, None, true, Some("trial-main")),
        (Caller::Unknown, Count::NoMark)
    );
    assert_eq!(
        caller_of(true, None, false, None),
        (Caller::Main, Count::NoHooks)
    );
    assert_eq!(
        caller_of(false, None, true, None),
        (Caller::Main, Count::NoNumber)
    );
}

#[test]
fn a_main_agent_of_another_type_is_unknown() {
    let m = mark("s", None, Some("trial-helper"));
    assert_eq!(
        caller_of(true, Some(&m), true, Some("trial-main")),
        (Caller::Unknown, Count::TypeMismatch)
    );
    assert_eq!(
        caller_of(true, Some(&m), true, None),
        (Caller::Main, Count::Joined)
    );
    let plain = mark("s", None, None);
    assert_eq!(
        caller_of(true, Some(&plain), true, Some("trial-main")),
        (Caller::Main, Count::Joined)
    );
}

#[test]
fn an_unknown_caller_makes_no_agent() {
    // a doubt (no mark in a session with hooks) gives no id: the hub asks the writer for nothing
    let (caller, _) = caller_of(true, None, true, Some("trial-main"));
    assert_eq!(crate::agent_ids::helper_of(&caller), None);
    assert!(!crate::agent_ids::names_an_agent(&caller));
    assert!(crate::agent_ids::names_an_agent(&Caller::Main));
}

#[test]
fn a_late_mark_is_counted_and_not_given_to_another_call() {
    let mut marks = Marks::default();
    assert_eq!(marks.take(BRIDGE, "n1"), None);
    assert_eq!(
        marks.put(BRIDGE, "n1", mark("s", Some("a"), None)),
        Put::Late
    );
    assert_eq!(marks.take(BRIDGE, "n1"), None);
}

#[test]
fn a_bridge_keeps_at_most_256_marks_and_drops_them_with_it() {
    let mut marks = Marks::default();
    for i in 0..300 {
        marks.put(BRIDGE, &format!("n{i}"), mark("s", Some("a"), None));
    }
    assert_eq!(marks.take(BRIDGE, "n0"), None);
    assert!(marks.take(BRIDGE, "n299").is_some());
    marks.drop_bridge(BRIDGE);
    assert_eq!(marks.take(BRIDGE, "n298"), None);
}

#[derive(Clone, Debug)]
enum Op {
    /// The hook of agent A for the call NUMBER runs (lost or late hooks are the ones that the order leaves out).
    Hook {
        agent: u8,
        number: u8,
    },
    /// Agent A makes the call NUMBER.
    Call {
        agent: u8,
        number: u8,
    },
    BridgeGone,
    HubRestart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..3u8, 0..6u8).prop_map(|(agent, number)| Op::Hook { agent, number }),
        4 => (0..3u8, 0..6u8).prop_map(|(agent, number)| Op::Call { agent, number }),
        1 => Just(Op::BridgeGone),
        1 => Just(Op::HubRestart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Numbers are those of the calls: a number is used by one agent, or two agents hook it before its call. Then a call
    /// gets its own agent's mark or none.
    #[test]
    fn a_call_never_gets_another_agents_name(ops in prop::collection::vec(op(), 0..60)) {
        let mut marks = Marks::default();
        // a number belongs to the agent that first hooks or calls with it; another agent's hook for it is a double
        let mut owner = std::collections::HashMap::<u8, u8>::new();
        let mut doubled = std::collections::HashSet::<u8>::new();
        for o in ops {
            match o {
                Op::Hook { agent, number } => {
                    let first = *owner.entry(number).or_insert(agent);
                    if first != agent {
                        doubled.insert(number);
                    }
                    marks.put(BRIDGE, &number.to_string(), mark("s", Some(&agent.to_string()), None));
                }
                Op::Call { agent, number } => {
                    // another agent does not call with a number that is not its own
                    let first = *owner.entry(number).or_insert(agent);
                    if first != agent && !doubled.contains(&number) {
                        continue;
                    }
                    let got = marks.take(BRIDGE, &number.to_string());
                    if let Some(m) = got {
                        prop_assert_eq!(m.agent_id, Some(agent.to_string()));
                    }
                }
                // the numbers end with their bridge
                Op::BridgeGone => {
                    marks.drop_bridge(BRIDGE);
                    owner.clear();
                    doubled.clear();
                }
                Op::HubRestart => {
                    marks = Marks::default();
                    owner.clear();
                    doubled.clear();
                }
            }
        }
    }
}
