//! test-pattern: D
use serde_json::json;

use super::*;

#[test]
fn the_card_names_the_real_sandbox() {
    assert_eq!(
        sandbox_says(reach_of(true, norn::matrix::Role::Chat), false),
        "The sandbox holds it: no open internet, and your files are read only."
    );
    assert_eq!(
        sandbox_says(reach_of(true, norn::matrix::Role::Worker), true),
        "The sandbox holds it: it can use the internet, and it writes only its own copy of the project."
    );
    assert_eq!(
        sandbox_says(reach_of(false, norn::matrix::Role::Chat), false),
        "This agent runs with no sandbox."
    );
}

fn question(kind: &str, command: &str, lasting_yes: bool) -> Question {
    Question {
        call_id: "t1".into(),
        step: crate::grants::Step {
            kind: kind.into(),
            title: Some(command.into()),
            input: json!({"command": command}),
            paths: Vec::new(),
        },
        action: Action::CommandRun,
        facts: Facts::default(),
        listed_file: false,
        lasting_yes,
        pass: None,
    }
}

const ASK: (Verdict, Verdict) = (Verdict::Ask, Verdict::Ask);

fn answered(q: &Question) -> bool {
    q.may_be_answered(Some(Reach::Reads), ASK).is_some()
}

#[test]
fn the_always_ask_list_wins() {
    assert!(answered(&question("execute", "cargo test", true)));
    for command in [
        "git push",
        "rm -r target",
        "bash -c 'cargo test'",
        "sudo ls",
    ] {
        assert!(!answered(&question("execute", command, true)), "{command}");
    }
    assert!(!answered(&question("execute", "cargo test", false)));
    let mut listed = question("edit", "x", true);
    listed.listed_file = true;
    assert!(!answered(&listed));
    for action in [Action::PushMain, Action::PushCi] {
        let mut q = question("execute", "cargo test", true);
        q.action = action;
        assert!(!answered(&q), "{action:?}");
    }
}

#[test]
fn never_wins_over_a_rule() {
    let q = question("execute", "cargo test", true);
    for verdict in [Verdict::Never, Verdict::Allow] {
        let said = q.may_be_answered(Some(Reach::Reads), (verdict, Verdict::Ask));
        assert_eq!(said, None, "{verdict:?}");
    }
    let mut commit = question("execute", "git commit -m x && cargo test", true);
    commit.action = Action::Commit;
    assert!(answered(&commit));
    let run_never = (Verdict::Ask, Verdict::Never);
    assert_eq!(commit.may_be_answered(Some(Reach::Reads), run_never), None);
}

#[test]
fn a_session_with_no_sandbox_gets_no_rule() {
    use norn::matrix::Role;
    assert_eq!(reach_of(false, Role::Chat), None);
    assert_eq!(reach_of(false, Role::Worker), None);
    assert_eq!(reach_of(true, Role::Chat), Some(Reach::Reads));
    assert_eq!(reach_of(true, Role::Worker), Some(Reach::Writes));
    let q = question("execute", "cargo test", true);
    assert_eq!(q.may_be_answered(reach_of(false, Role::Chat), ASK), None);
}

#[test]
fn a_waiting_question_goes_through_the_whole_order() {
    let held = [
        (None, true),
        (None, false),
        (Some(1), true),
        (Some(1), false),
        (Some(2), true),
        (Some(2), true),
    ];
    assert_eq!(released(&held), [true, false, false, false, true, true]);
}

#[test]
fn an_unknown_input_key_asks() {
    let call = |input: serde_json::Value| call_of(&input);
    let plain = json!({"command": "cargo test", "description": "d", "timeout": 1,
                       "dangerouslyDisableSandbox": false});
    assert_eq!(call(plain).unwrap().command, "cargo test");
    let moved = json!({"command": "ls", "workdir": "/w"});
    assert_eq!(call(moved).unwrap().folder, Some("/w".into()));
    for input in [
        json!({"command": "ls", "shell": "/tmp/x"}),
        json!({"command": "ls", "env": {}}),
        json!({"command": "ls", "dangerouslyDisableSandbox": true}),
        json!({"command": "ls", "sandbox_permissions": "require_escalated"}),
        json!({"command": ["bash", "-lc", "ls"]}),
        json!({"command": "ls", "cwd": 1}),
        json!("ls"),
        json!(null),
    ] {
        assert_eq!(call(input.clone()), None, "{input}");
    }
}

#[test]
fn a_kept_folder_asks() {
    let moves = |command: &str| moves_shell(Some(&json!({"command": command})));
    assert!(!moves("cargo test && ls src"));
    assert!(moves("cd sub && ls"));
    assert!(moves("ls && pushd sub"));
    assert!(moves("ls $(pwd)"));
    assert!(moves_shell(None));
}
