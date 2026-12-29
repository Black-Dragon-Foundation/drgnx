//! The hub's phase rows from a job's phase history.

use super::*;
use crate::runners::job::phase::{End, Held, How, Site, Why};
use forseti::Verdict;

fn ev(at: u64, phase: Phase) -> JobEvent {
    JobEvent { at, phase }
}

fn site() -> Site {
    Site::Runner("desk".into())
}

fn queued(at: u64) -> JobEvent {
    ev(
        at,
        Phase::Ready {
            why: Why::New(None),
            since: at,
            deadline: None,
        },
    )
}

fn ended(at: u64) -> JobEvent {
    ev(
        at,
        Phase::Ended(End {
            verdict: Verdict::Pass,
            at,
            how: How::Ran(site()),
            failure: None,
            cache: None,
            phases: vec![],
        }),
    )
}

fn pairs(r: &[PhaseRow]) -> Vec<(String, u64, f64)> {
    r.iter()
        .map(|x| (x.phase.clone(), x.start, x.secs))
        .collect()
}

/// [D] A job that waited, was held for an artifact, started and ran: one row for each, each as long as the job stayed in it.
#[test]
fn the_history_of_a_job_gives_one_row_for_each_phase() {
    let h = vec![
        queued(100),
        ev(
            130,
            Phase::Held(Held::Inputs {
                machine: "desk".into(),
                waits: vec!["deps".into()],
            }),
        ),
        ev(
            160,
            Phase::Starting {
                site: site(),
                attempt: 1,
                since: 160,
                unit: "j.1".into(),
            },
        ),
        ev(
            161,
            Phase::Running {
                site: site(),
                attempt: 1,
            },
        ),
        ended(400),
    ];
    assert_eq!(
        pairs(&rows(&h, 999)),
        vec![
            ("queued".into(), 100, 30.0),
            ("held-inputs".into(), 130, 30.0),
            ("starting".into(), 160, 1.0),
            ("running".into(), 161, 239.0),
        ]
    );
}

/// [D] A wait whose reason changed is still one wait: the steps of one phase are one row.
#[test]
fn steps_in_the_same_phase_are_one_row() {
    let h = vec![queued(10), queued(20), queued(35), ended(50)];
    assert_eq!(pairs(&rows(&h, 99)), vec![("queued".into(), 10, 40.0)]);
}

/// [D] A job that has not ended: its last row lasts up to now.
#[test]
fn a_job_that_goes_on_has_its_last_row_up_to_now() {
    let h = vec![
        queued(10),
        ev(
            30,
            Phase::Running {
                site: site(),
                attempt: 1,
            },
        ),
    ];
    assert_eq!(
        pairs(&rows(&h, 75)),
        vec![("queued".into(), 10, 20.0), ("running".into(), 30, 45.0)]
    );
}

/// [D] A job with no history has no rows, and a clock that went back never gives a negative length.
#[test]
fn no_history_has_no_rows_and_a_length_is_never_negative() {
    assert!(rows(&[], 5).is_empty());
    let h = vec![queued(100)];
    assert_eq!(pairs(&rows(&h, 90)), vec![("queued".into(), 100, 0.0)]);
}

/// [D] The rows of a runner's result: every one that reads, in order (a name this hub does not know too); a broken one is
/// dropped; a result with no list (an older runner's) has none.
#[test]
fn the_rows_of_a_result_skip_a_broken_one_and_an_older_result_has_none() {
    let v = serde_json::json!({"phases": [
        {"phase": "command", "start": 5, "secs": 1.0},
        {"phase": "x-new", "start": 6, "secs": 2.0},
        {"nope": 1},
    ]});
    assert_eq!(
        pairs(&of_result(&v)),
        vec![("command".into(), 5, 1.0), ("x-new".into(), 6, 2.0)]
    );
    assert!(of_result(&serde_json::json!({"verdict": "Pass"})).is_empty());
}
