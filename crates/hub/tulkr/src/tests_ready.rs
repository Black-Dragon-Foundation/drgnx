//! The ready rules over the notices of a server: no server, no pipe, no clock. test-pattern: pure (D).
use super::notices::Notice;
use super::ready::{Readiness, Rule, State, step};
use serde_json::{Value, json};

fn notice(method: &str, params: Value) -> Notice {
    Notice {
        method: method.into(),
        params,
    }
}

fn status_rule() -> Rule {
    Rule::Notification {
        method: "x/status".into(),
        field: "quiescent".into(),
        ready: vec![json!(true)],
        failed: Some(("health".into(), vec![json!("error")])),
    }
}

/// The readiness after each of NOTICES.
fn run(rule: &Rule, notices: &[Notice]) -> Vec<Readiness> {
    let mut state = State::new(rule);
    notices
        .iter()
        .map(|n| {
            state = step(&state, n);
            state.readiness()
        })
        .collect()
}

#[test]
fn ready_is_the_last_status_and_new_work_takes_it_back() {
    use Readiness::Loading;
    let ready = || Readiness::Ready { proved: true };
    let status = |quiet: bool| notice("x/status", json!({"quiescent": quiet, "health": "ok"}));
    assert_eq!(State::new(&status_rule()).readiness(), Loading);
    assert_eq!(
        run(
            &status_rule(),
            &[
                status(false),
                status(true),
                notice("x/other", json!({"quiescent": false})),
                status(false),
                status(true),
            ]
        ),
        [Loading, ready(), ready(), Loading, ready()]
    );
    let progress = |token: u32, kind: &str| {
        notice(
            "$/progress",
            json!({"token": token, "value": {"kind": kind}}),
        )
    };
    assert_eq!(
        run(
            &Rule::Progress,
            &[
                progress(1, "begin"),
                progress(2, "begin"),
                progress(1, "end"),
                progress(2, "report"),
                progress(2, "end"),
                progress(3, "begin"),
            ]
        ),
        [Loading, Loading, Loading, Loading, ready(), Loading]
    );
}

#[test]
fn a_server_that_says_it_failed_is_not_ready() {
    let failed = notice("x/status", json!({"quiescent": true, "health": "error"}));
    assert_eq!(
        run(&status_rule(), &[failed]),
        [Readiness::Failed(json!("error"))]
    );
}

#[test]
fn a_server_with_no_word_of_ready_is_ready_and_that_is_not_proved() {
    let unproved = Readiness::Ready { proved: false };
    assert_eq!(State::new(&Rule::Initialized).readiness(), unproved);
    assert_eq!(State::new(&Rule::Progress).readiness(), unproved);
}
