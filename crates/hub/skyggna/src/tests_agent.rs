//! The partner agent's rules (D4, `agent.rs`) that need no hub: which matrix row gates each tool, the user's step
//! winning, an agent removing only its own marks, and what makes a fix pass and be offered.  The tools' wiring through
//! the hub is the conformance scenarios `test/conformance/debug/partner-agent-*.jsonl` (a mock ACP agent, and in
//! `partner-agent-investigates` the mock adapter).

use super::agent::{Predicate, action_of, may_remove, offer, passes, predicate, still_at};
use super::fork::{RunEnd, Watch};
use runstav::methods::matrix::Action;
use serde_json::json;
use std::collections::BTreeSet;

#[test]
fn a_debug_read_gives_no_source_value_or_name_of_a_private_file() {
    let private = BTreeSet::from(["/p/.env".to_owned()]);
    let kept = "MADE_UP";
    let answers = [
        (
            "sessions",
            json!({"sessions": [{"stop": {"locals": [{"value": kept}],
                "frames": [{"source": {"path": "/p/.env", "name": ".env"}}]}}]}),
        ),
        (
            "runs",
            json!({"runs": [{"unsaved": ["/p/.env"], "probes": [{"path": "/p/.env"}]}]}),
        ),
        (
            "run",
            json!({"stops": [{"path": "/p/.env"}], "lanes": [{"path": "/p/.env", "hits": [{"value": kept}]}]}),
        ),
        (
            "stop",
            json!({"stop": {"path": "/p/.env"}, "capture": {"scopes": [kept], "description": kept},
                "heaps": [kept], "source": {"path": "/p/.env", "text": kept}}),
        ),
        (
            "fork",
            json!({"at": {"path": "/p/.env"}, "lanes": [kept], "matched": {"first": kept},
                "now": {"path": "/p/.env", "locals": [kept]}}),
        ),
    ];
    for (what, mut v) in answers {
        super::agent::hide(what, &mut v, &private, false);
        let said = v.to_string();
        assert!(
            !said.contains(kept) && !said.contains(".env"),
            "{what}: {said}"
        );
        assert!(said.contains(super::agent::PRIVATE_FILE), "{what}: {said}");
    }
    // a fork of a run that went into a private file gives no values, wherever it ends
    let mut fork = json!({"now": {"value": kept}, "lanes": [kept], "matched": {"first": kept}});
    super::agent::hide("fork", &mut fork, &BTreeSet::new(), true);
    assert!(!fork.to_string().contains(kept), "{fork}");
    // a normal file keeps all
    let mut v = json!({"stop": {"path": "/p/a.py"}, "capture": {"scopes": [kept]}});
    let was = v.clone();
    super::agent::hide("stop", &mut v, &private, false);
    assert_eq!(v, was);
}

#[test]
fn a_deny_list_that_cannot_be_read_is_an_error_of_the_read() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        eitri::fs::create_dir_all(b, &config).unwrap();
        eitri::fs::write(b, config.join(norn::deny::DENY_FILE), "not a list [").unwrap();
        let load = norn::deny::DenyList::load(b, &dir.path().join("home"), &config);
        let deny = norn::deny::SharedDeny::new(load);
        let got = saman::Executor::new(1)
            .unwrap()
            .drive(super::agent::private_list(Some(deny)));
        assert!(got.is_err());
    })
    .unwrap();
}

/// Catches: a file that is named by its whole path and is not found as private.
#[test]
fn a_private_file_is_found_by_its_whole_path() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (home, config) = (dir.path().join("home"), dir.path().join("config"));
        let project = dir.path().join("p");
        for folder in [&home, &config, &project] {
            eitri::fs::create_dir_all(b, folder).unwrap();
        }
        let (secret, plain) = (project.join(".env"), project.join("a.py"));
        eitri::fs::write(b, &secret, "MADE_UP=1\n").unwrap();
        eitri::fs::write(b, &plain, "pass\n").unwrap();
        let deny = norn::deny::SharedDeny::new(norn::deny::DenyList::load(b, &home, &config));
        let said = json!({"stop": {"path": secret}, "capture": {"path": plain}});
        let found = saman::Executor::new(1).unwrap().drive(async {
            let list = super::agent::private_list(Some(deny)).await?;
            super::agent::private_in(list, &said).await
        });
        let want = secret.to_str().unwrap().to_owned();
        assert_eq!(found.unwrap(), BTreeSet::from([want]));
    })
    .unwrap();
}

#[test]
fn each_tool_is_gated_by_its_row() {
    let none = json!({});
    assert_eq!(action_of("debug_read", &none), Some(Action::DebugRead));
    // an expression for a heap graph is evaluated in the program: a live evaluate, which asks
    let heap = json!({"what": "heap", "debug_session": "d1", "expr": "open('x').read()"});
    assert_eq!(action_of("debug_read", &heap), Some(Action::DebugLiveEval));
    for plain in [
        json!({"what": "heap", "debug_session": "d1"}),
        json!({"what": "heap", "debug_session": "d1", "expr": null}),
        json!({"what": "stop", "run": "r", "stop": 1, "expr": "x"}),
    ] {
        assert_eq!(
            action_of("debug_read", &plain),
            Some(Action::DebugRead),
            "{plain}"
        );
    }
    assert_eq!(
        action_of("debug_hypothesis", &none),
        Some(Action::DebugRead)
    );
    assert_eq!(action_of("debug_probe", &none), Some(Action::DebugProbe));
    assert_eq!(action_of("debug_fork", &none), Some(Action::DebugFork));
    assert_eq!(action_of("debug_fix", &none), Some(Action::DebugFork));
    // in the user's live process: an evaluate is live-eval, a step is drive
    assert_eq!(
        action_of("debug_live", &json!({"op": "evaluate"})),
        Some(Action::DebugLiveEval)
    );
    for op in ["continue", "next", "step-in", "step-out"] {
        assert_eq!(
            action_of("debug_live", &json!({"op": op})),
            Some(Action::DebugDrive)
        );
    }
    assert_eq!(action_of("history_fork", &none), None);
}

#[test]
fn the_users_step_wins() {
    assert!(still_at("d1", 4, Some(4)).is_ok());
    let e = still_at("d1", 4, Some(5)).unwrap_err();
    assert!(
        e.message().contains("moved on since stop 4")
            && e.message().contains("the user's step wins"),
        "{e}"
    );
    let e = still_at("d1", 4, None).unwrap_err();
    assert!(e.message().contains("not stopped"), "{e}");
}

#[test]
fn a_fix_passes_only_a_clean_exit_without_the_failure() {
    let p = predicate(&json!({"exception": "stock.py:9"})).unwrap();
    assert_eq!(
        p,
        Predicate {
            watch: Watch::Exception {
                path: "stock.py".into(),
                line: 9
            },
            not: None
        }
    );
    let clean = RunEnd {
        exit: Some(0),
        ..RunEnd::default()
    };
    assert!(passes(&p, &clean).is_ok());
    let raised = RunEnd {
        exception_at: Some(("stock.py".into(), 9)),
        ..clean.clone()
    };
    assert!(
        passes(&p, &raised)
            .unwrap_err()
            .message()
            .contains("still raised at stock.py:9")
    );
    let failed = RunEnd {
        exit: Some(1),
        ..RunEnd::default()
    };
    assert!(
        passes(&p, &failed)
            .unwrap_err()
            .message()
            .contains("exited with 1")
    );
    let slow = RunEnd {
        timed_out: true,
        ..RunEnd::default()
    };
    assert!(
        passes(&p, &slow)
            .unwrap_err()
            .message()
            .contains("time box")
    );
    let q = predicate(&json!({"probe": "stock.py:22", "expr": "reserve", "not": "-1"})).unwrap();
    let bad = RunEnd {
        exit: Some(0),
        probe_values: vec!["3".into(), "-1".into()],
        ..RunEnd::default()
    };
    assert!(
        passes(&q, &bad)
            .unwrap_err()
            .message()
            .contains("still shows -1")
    );
    assert!(predicate(&json!({"probe": "stock.py:22"})).is_err());
    assert!(predicate(&json!({"exception": "stock.py"})).is_err());
}

/// An agent removes only its own probes and breakpoints: never the user's, never another agent's.
#[test]
fn an_agent_removes_only_its_own_marks() {
    assert!(may_remove("breakpoint b1", Some("s1"), "s1").is_ok());
    let e = may_remove("breakpoint b1", None, "s1").unwrap_err();
    assert!(e.message().contains("breakpoint b1 is not yours"), "{e}");
    assert!(may_remove("probe p2", Some("s2"), "s1").is_err());
}

/// A fix is offered (the `debug-investigation` event's data) only when its run passes; a fix that still fails is not.
#[test]
fn a_fix_that_still_fails_is_not_offered() {
    let p = predicate(&json!({"exception": "stock.py:9"})).unwrap();
    let args = json!({"hypothesis": "s1-h1", "run": "r1", "files": [{"path": "stock.py", "text": "x"}],
                      "predicate": {"exception": "stock.py:9"}});
    let raised = RunEnd {
        exit: Some(1),
        exception_at: Some(("stock.py".into(), 9)),
        ..RunEnd::default()
    };
    let why = offer(&p, &raised, &args, "/p", "s1").unwrap_err();
    assert!(why.message().contains("still raised"), "{why}");
    let clean = RunEnd {
        exit: Some(0),
        ..RunEnd::default()
    };
    let v = offer(&p, &clean, &args, "/p", "s1").unwrap();
    assert_eq!(v["fix"]["hypothesis"], json!("s1-h1"));
    assert_eq!(v["fix"]["agent"], json!("s1"));
    assert_eq!(v["root"], json!("/p"));
}
