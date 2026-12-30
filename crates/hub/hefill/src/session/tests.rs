//! The agent session's join, its end and its restart, on a real `runtime.db`-shaped table.
//!
//! test-pattern: property (proptest over random event sequences, restarts included; the plain tests are one case each)

use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;

fn key(text: &str) -> AgentId {
    AgentId(text.to_owned())
}

/// A scratch file with the session table.
fn db() -> (tempfile::TempDir, urdr::Connection) {
    let dir = tempfile::tempdir().expect("a folder");
    let c = urdr::open_fixture(&dir.path().join("session.db")).expect("a scratch store");
    urdr::run_script(&c, CREATE).expect("the table");
    urdr::run_script(&c, crate::seen::CREATE).expect("the ledger's tables");
    (dir, c)
}

fn hook(id: &str, source: StartSource) -> SessionEvent {
    SessionEvent::Hook {
        id: id.to_owned(),
        source,
    }
}

#[test]
fn a_hook_session_joins_the_bridge_of_its_agent_process() {
    let (_dir, c) = db();
    let agent = key("ext:claude:4242-ab");
    transition(&c, &agent, SessionEvent::Bridge).unwrap();
    // the hook runs in a child of the agent: its own pid first, the agent's next
    let joined = join(
        &c,
        "claude",
        &[4300, 4242],
        hook("claude:s1", StartSource::Startup),
    )
    .unwrap();
    assert_eq!(joined, Some(agent.clone()));
    assert_eq!(key_of_hook(&c, "claude:s1").unwrap(), Some(agent));
}

#[test]
fn a_hook_joins_no_bridge_that_is_not_its_agent_process_and_kind() {
    let (_dir, c) = db();
    transition(&c, &key("ext:claude:4242-ab"), SessionEvent::Bridge).unwrap();
    transition(&c, &key("ext:codex:4300-cd"), SessionEvent::Bridge).unwrap();
    // 4300 is the pid of a bridge, but of another kind; 4242 is not an ancestor of this hook
    let joined = join(
        &c,
        "claude",
        &[4300, 77],
        hook("claude:s2", StartSource::Startup),
    )
    .unwrap();
    assert_eq!(joined, None);
    assert_eq!(key_of_hook(&c, "claude:s2").unwrap(), None);
    // an agent whose bridge is not attached has no session to join
    let none = join(
        &c,
        "claude",
        &[9000],
        hook("claude:s3", StartSource::Startup),
    )
    .unwrap();
    assert_eq!(none, None);
}

#[test]
fn a_clear_makes_the_new_hook_session_the_only_one_and_the_end_of_the_old_one_changes_nothing() {
    let (_dir, c) = db();
    let agent = key("ext:claude:4242-ab");
    transition(&c, &agent, SessionEvent::Bridge).unwrap();
    join(
        &c,
        "claude",
        &[4242],
        hook("claude:s1", StartSource::Startup),
    )
    .unwrap();
    join(&c, "claude", &[4242], hook("claude:s2", StartSource::Clear)).unwrap();
    assert_eq!(key_of_hook(&c, "claude:s1").unwrap(), None);
    assert_eq!(key_of_hook(&c, "claude:s2").unwrap(), Some(agent.clone()));
    // the old session's end arrives after the new one's start (the CLI's order): the new one stays
    join(
        &c,
        "claude",
        &[4242],
        SessionEvent::HookEnd {
            id: "claude:s1".into(),
        },
    )
    .unwrap();
    assert_eq!(key_of_hook(&c, "claude:s2").unwrap(), Some(agent));
}

/// An agent with a bridge, a hook session `claude:s1` and one range in its seen ledger.
fn agent_with_a_ledger() -> (tempfile::TempDir, urdr::Connection, AgentId) {
    use crate::seen::{Put, SeenEvent};
    let (dir, c) = db();
    let agent = key("ext:claude:4242-ab");
    transition(&c, &agent, SessionEvent::Bridge).unwrap();
    join(
        &c,
        "claude",
        &[4242],
        hook("claude:s1", StartSource::Startup),
    )
    .unwrap();
    let put = Put {
        handle: crate::handle::Handle::of("a.rs", None, "x\n", 1, 1),
        text: "x\n".to_owned(),
    };
    crate::seen::transition(
        &c,
        &agent.0,
        SeenEvent::Sent {
            entries: vec![put],
            keep: 40,
        },
    )
    .unwrap();
    (dir, c, agent)
}

#[test]
fn a_clear_or_a_compaction_of_the_agent_empties_its_ledger() {
    use crate::seen::{ResetWhy, SeenState, ledger_of, state_of};
    for (source, why) in [
        (StartSource::Clear, ResetWhy::Clear),
        (StartSource::Compact, ResetWhy::Compact),
    ] {
        let (_dir, c, agent) = agent_with_a_ledger();
        join(&c, "claude", &[4242], hook("claude:s2", source)).unwrap();
        assert!(ledger_of(&c, &agent.0).unwrap().is_empty(), "{source:?}");
        assert_eq!(
            state_of(&c, &agent.0).unwrap(),
            Some(SeenState::Reset { why, calls: 1 }),
            "{source:?}"
        );
    }
}

#[test]
fn a_start_a_resume_and_the_end_of_a_hook_session_keep_the_ledger() {
    use crate::seen::ledger_of;
    for ev in [
        hook("claude:s2", StartSource::Startup),
        hook("claude:s2", StartSource::Resume),
        SessionEvent::HookEnd {
            id: "claude:s1".into(),
        },
    ] {
        let (_dir, c, agent) = agent_with_a_ledger();
        join(&c, "claude", &[4242], ev.clone()).unwrap();
        assert_eq!(ledger_of(&c, &agent.0).unwrap().len(), 1, "{ev:?}");
    }
}

#[test]
fn a_clear_in_a_process_that_is_no_attached_agent_empties_no_ledger() {
    use crate::seen::ledger_of;
    let (_dir, c, agent) = agent_with_a_ledger();
    let joined = join(&c, "claude", &[9000], hook("claude:s9", StartSource::Clear)).unwrap();
    assert_eq!(joined, None);
    assert_eq!(ledger_of(&c, &agent.0).unwrap().len(), 1);
}

#[test]
fn the_agent_process_end_makes_the_session_gone() {
    let (_dir, c) = db();
    let agent = key("ext:claude:4242-ab");
    transition(&c, &agent, SessionEvent::Bridge).unwrap();
    join(
        &c,
        "claude",
        &[4242],
        hook("claude:s1", StartSource::Startup),
    )
    .unwrap();
    // the hub's pidfd for the agent process fires
    let state = transition(&c, &agent, SessionEvent::ProcessEnded).unwrap();
    assert!(
        matches!(
            state,
            SessionState::Gone {
                why: GoneWhy::ProcessEnded
            }
        ),
        "{state:?}"
    );
    assert_eq!(state_of(&c, &agent).unwrap(), Some(state));
    assert_eq!(
        key_of_hook(&c, "claude:s1").unwrap(),
        None,
        "a gone session has no hook"
    );
    // a late bridge event and a restart change nothing
    let late = transition(&c, &agent, SessionEvent::Bridge).unwrap();
    assert!(matches!(
        late,
        SessionState::Gone {
            why: GoneWhy::ProcessEnded
        }
    ));
}

#[test]
fn at_start_a_session_with_no_process_is_gone() {
    let (_dir, c) = db();
    let (gone, runs) = (key("ext:claude:1-aa"), key("ext:claude:2-bb"));
    for k in [&gone, &runs] {
        transition(&c, k, SessionEvent::Bridge).unwrap();
    }
    let running = restore(&c, |k| *k == runs).unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0], runs);
    assert!(matches!(
        state_of(&c, &gone).unwrap(),
        Some(SessionState::Gone {
            why: GoneWhy::HubStartFoundNoProcess
        })
    ));
    // the agent that runs lost its bridge with the old hub
    assert!(matches!(
        state_of(&c, &runs).unwrap(),
        Some(SessionState::Live { bridge: false, .. })
    ));
    // the next start drops the ended row
    restore(&c, |_| true).unwrap();
    assert_eq!(state_of(&c, &gone).unwrap(), None);
}

#[test]
fn an_identity_names_its_kind_pid_and_hash() {
    let k = key("ext:claude:4242-ab12cd");
    assert_eq!(
        (k.kind(), k.pid(), k.hash()),
        (Some("claude"), Some(4242), Some("ab12cd"))
    );
    let bare = key("ext:zed:7");
    assert_eq!(
        (bare.kind(), bare.pid(), bare.hash()),
        (Some("zed"), Some(7), None)
    );
    assert_eq!(key("mcp:x").pid(), None);
    assert_eq!(key("ext:claude:x-ab").pid(), None);
}

fn any_key() -> impl Strategy<Value = AgentId> {
    prop_oneof![
        Just(key("ext:claude:11-aa")),
        Just(key("ext:claude:12-bb")),
        Just(key("ext:codex:13-cc")),
    ]
}

fn any_event() -> impl Strategy<Value = SessionEvent> {
    let source = prop_oneof![
        Just(StartSource::Startup),
        Just(StartSource::Resume),
        Just(StartSource::Clear),
        Just(StartSource::Compact),
    ];
    prop_oneof![
        Just(SessionEvent::Bridge),
        Just(SessionEvent::BridgeLost),
        ("[a-c]", source).prop_map(|(id, source)| hook(&format!("claude:{id}"), source)),
        "[a-c]".prop_map(|id| SessionEvent::HookEnd {
            id: format!("claude:{id}")
        }),
        Just(SessionEvent::Worktree("/work/tree".into())),
        Just(SessionEvent::MainType("trial-main".into())),
        prop::option::of("[a-b]").prop_map(|agent| SessionEvent::Marked { agent }),
        "[a-b]".prop_map(|a| SessionEvent::Ids {
            main: "session:a1".into(),
            agent: Some((a, "session:a2".into())),
        }),
        Just(SessionEvent::ProcessEnded),
        Just(SessionEvent::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Random events on three agents, with hub restarts between them (each agent's process runs or not at the restart):
    /// the stored row is the pure table's answer; an ended session never lives again and keeps its reason; a restart
    /// twice is a restart once; a process end ends a session from every state.
    #[test]
    fn agent_session_property_reasons_ends_stop_and_restart(
        steps in proptest::collection::vec((any_key(), any_event(), proptest::option::of(proptest::collection::vec(any::<bool>(), 3))), 1..24)
    ) {
        let (_dir, c) = db();
        let all = [key("ext:claude:11-aa"), key("ext:claude:12-bb"), key("ext:codex:13-cc")];
        let mut model: BTreeMap<AgentId, SessionState> = BTreeMap::new();
        for (k, ev, restart) in steps {
            let want = step(model.get(&k), &ev);
            let got = transition(&c, &k, ev).unwrap();
            prop_assert_eq!(&got, &want);
            prop_assert_eq!(state_of(&c, &k).unwrap(), Some(want.clone()));
            if let (Some(SessionState::Gone { why }), SessionState::Live { .. }) = (model.get(&k), &want) {
                prop_assert!(false, "an ended session lives again: {:?}", why);
            }
            model.insert(k, want);
            if let Some(runs) = restart {
                let alive = |k: &AgentId| all.iter().position(|a| a == k).is_some_and(|i| runs[i]);
                let first = restore(&c, alive).unwrap();
                // the model: ended rows go; a live one with no process ends, one with a process loses its bridge
                model.retain(|_, s| matches!(s, SessionState::Live { .. }));
                for (k, s) in &mut model {
                    let ev = if alive(k) { SessionEvent::BridgeLost } else { SessionEvent::Restart };
                    let next = step(Some(&*s), &ev);
                    *s = next;
                }
                let second = restore(&c, alive).unwrap();
                // a restart twice is a restart once: the same keys run, and no row changed but the dead ones' removal
                prop_assert_eq!(&first, &second);
                model.retain(|_, s| matches!(s, SessionState::Live { .. }));
                for (k, want) in &model {
                    let got = state_of(&c, k).unwrap();
                    prop_assert_eq!(got.as_ref(), Some(want));
                }
            }
        }
        for k in &all {
            let ended = transition(&c, k, SessionEvent::ProcessEnded).unwrap();
            prop_assert!(matches!(ended, SessionState::Gone { .. }), "stop works from every state");
        }
    }
}
