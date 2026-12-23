//! The task part's rules and the own-work texts, pure: the held polls, the time since the last dump and the dump itself are
//! given, so no test sleeps and none starts a real dump.
//! test-pattern: pure (D)

use super::*;
use std::cell::Cell;

fn held(ms: u128) -> Vec<(String, i64, String, u128)> {
    vec![("saman-worker".into(), 7, "deliver:run".into(), ms)]
}

const MIN: Duration = Duration::from_secs(60);

#[test]
fn a_held_worker_stops_the_task_dump_before_it_starts() {
    let ran = Cell::new(false);
    let text = tasks_part(&held(300), None, Ask::User, Limits::DEFAULT, || {
        ran.set(true);
        "the dump".into()
    });
    assert!(!ran.get(), "the dump was started with a worker held");
    assert!(text.starts_with("not run:"), "{text}");
    // it names the held thread, the task and the time, as the workers part does
    assert!(
        text.contains("saman-worker") && text.contains("deliver:run"),
        "{text}"
    );
    assert!(text.contains("300 ms"), "{text}");
    // nothing held: the dump runs
    let text = tasks_part(&[], None, Ask::User, Limits::DEFAULT, || "the dump".into());
    assert_eq!(text, "the dump");
}

#[test]
fn a_stall_asks_for_a_task_dump_once_in_the_limit_and_the_user_always_may() {
    let run = |since: Option<Duration>, ask: Ask| {
        tasks_part(&[], since, ask, Limits::DEFAULT, || "the dump".into())
    };
    let soon = Some(Duration::from_secs(10));
    let text = run(soon, Ask::Stall);
    assert!(text.starts_with("not run:"), "{text}");
    assert!(text.contains("10 s"), "{text}");
    assert_eq!(run(soon, Ask::User), "the dump");
    assert_eq!(run(Some(Duration::from_secs(31)), Ask::Stall), "the dump");
    assert_eq!(run(None, Ask::Stall), "the dump");
    // the limit is the setting's: 120 s holds a stall's ask that 31 s later would have run
    let slow = Limits {
        every: 2 * MIN,
        ..Limits::DEFAULT
    };
    let text = tasks_part(&[], Some(Duration::from_secs(31)), Ask::Stall, slow, || {
        "the dump".into()
    });
    assert!(text.starts_with("not run:"), "{text}");
}

#[test]
fn the_dump_runs_inside_the_hold_and_the_hold_ends_with_it() {
    let seen = Cell::new(None);
    let limits = Limits {
        bound: Duration::from_secs(9),
        ..Limits::DEFAULT
    };
    let text = tasks_part(&[], None, Ask::User, limits, || {
        seen.set(saman::stall::own_now(stund::real::instant()));
        "the dump".into()
    });
    assert_eq!(text, "the dump");
    let hold = seen
        .get()
        .expect("the dump ran with no hold of the runtime");
    assert_eq!(hold.cause, CAUSE);
    assert_eq!(saman::stall::own_now(stund::real::instant()), None);
    assert_eq!(saman::stall::own_counts(), vec![(CAUSE, 1)]);
    // a hold that is not started (a held worker) counts nothing
    tasks_part(&held(300), None, Ask::User, limits, || "x".into());
    assert_eq!(saman::stall::own_counts(), vec![(CAUSE, 1)]);
}

#[test]
fn the_limits_are_the_variables_else_the_defaults() {
    assert_eq!(Limits::from_vars(None, None), Limits::DEFAULT);
    assert_eq!(Limits::DEFAULT.bound, Duration::from_secs(3));
    assert_eq!(Limits::DEFAULT.every, Duration::from_secs(30));
    let set = Limits::from_vars(Some("5000"), Some("60"));
    assert_eq!(set.bound, Duration::from_secs(5));
    assert_eq!(set.every, MIN);
    // each on its own; a value that is not a number, or empty, is the default
    assert_eq!(Limits::from_vars(Some("nope"), Some("")), Limits::DEFAULT);
    assert_eq!(
        Limits::from_vars(Some(" 500 "), None),
        Limits {
            bound: Duration::from_millis(500),
            ..Limits::DEFAULT
        }
    );
}

#[test]
fn the_own_work_is_shown_now_and_counted_by_cause() {
    let now = Some(saman::stall::Own {
        cause: CAUSE,
        age: Duration::from_millis(420),
    });
    let counts = [(CAUSE, 3), ("test:other", 1)];
    let text = own_text(now, &counts);
    assert!(text.contains("task dump for 420 ms"), "{text}");
    assert!(
        text.contains("task dump: 3") && text.contains("test:other: 1"),
        "{text}"
    );
    let none = own_text(None, &[]);
    assert!(none.contains("none now"), "{none}");
    assert!(none.contains("no holds since the start"), "{none}");
    assert_eq!(
        own_json(now, &counts),
        json!({"now": {"cause": "task dump", "age_ms": 420},
               "holds": {"task dump": 3, "test:other": 1}})
    );
    assert_eq!(own_json(None, &[]), json!({"now": null, "holds": {}}));
}
