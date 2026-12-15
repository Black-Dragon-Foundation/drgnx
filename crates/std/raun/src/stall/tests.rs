//! The stall check's rules. test-pattern: D (pure, for the judge) and C (handshake, for the check: a task that holds the
//! test thread for a known time is the only wait, in real time because `saman::stall::holders` reads no clock).

use super::*;
use crate::Sandbox;
use saman::stall::Named;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

/// A task named `slow-task` whose one poll holds its thread for MS (real time).
fn slow(ms: u64) -> Named<impl Future<Output = ()>> {
    Named::new("slow-task".into(), async move {
        stund::real::sleep_blocking(Duration::from_millis(ms))
    })
}

/// The text of a panic's payload.
fn text_of(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default()
}

fn holder(task: &str) -> Vec<Holder> {
    vec![("worker".into(), 7, task.into(), 300)]
}

// one look that names a holder is a thread that was not scheduled; two in a row are a poll that held it; a look that
// names none starts the count again
#[test]
fn the_judge_wants_two_looks_in_a_row() {
    let mut j = Judge::default();
    assert_eq!(j.look(&holder("a")), None);
    assert_eq!(j.look(&[]), None);
    assert_eq!(j.look(&holder("a")), None, "not in a row");
    let said = j.look(&holder("a")).expect("two in a row");
    assert!(said.contains("`a` held worker for 300 ms"), "{said}");
}

// a poll that holds its thread for 600 ms fails the test at the check's end, and the failure names the task
#[test]
fn the_harness_fails_a_test_after_two_late_beats() {
    let check = StallCheck::start(Duration::from_millis(250));
    saman::block_on_current(slow(600));
    let ended = catch_unwind(AssertUnwindSafe(|| drop(check)));
    assert!(ended.is_err(), "the check ended without a failure");
    let said = ended.err().map(|p| text_of(p.as_ref())).unwrap_or_default();
    assert!(
        said.contains("slow-task"),
        "the failure names the task: {said}"
    );
}

// a sandbox's check works on the virtual clock, where the hub's own detector is off: the held poll is named when the
// sandbox ends
#[test]
fn the_harness_names_a_held_poll_on_the_virtual_clock() {
    let sb = Sandbox::new();
    saman::block_on_current(slow(600));
    let ended = catch_unwind(AssertUnwindSafe(|| drop(sb)));
    assert!(ended.is_err(), "the sandbox ended without a failure");
    let said = ended.err().map(|p| text_of(p.as_ref())).unwrap_or_default();
    assert!(
        said.contains("slow-task"),
        "the failure names the task: {said}"
    );
}

// a poll that holds its thread for one look only (it ends before the second) is no failure. The poll makes the one look
// itself, so it is held at that look and at no other, whatever the time the poll takes
#[test]
fn one_late_look_alone_does_not_fail() {
    let check = Arc::new(StallCheck::manual(Duration::ZERO));
    let looker = check.clone();
    let held = Named::new("slow-task".into(), async move { looker.look_now() });
    saman::block_on_current(held);
    // a look after the poll names no holder: the count starts again
    check.look_now();
    assert!(
        saman::lock(&check.said).is_none(),
        "one look named a holder: no stall"
    );
}

// two looks in one held poll are a stall, and the failure names the task
#[test]
fn two_looks_in_one_poll_fail_the_test_and_name_the_task() {
    let check = Arc::new(StallCheck::manual(Duration::ZERO));
    let looker = check.clone();
    let held = Named::new("slow-task".into(), async move {
        looker.look_now();
        looker.look_now();
    });
    saman::block_on_current(held);
    // taken, so the drop of the check does not fail this test with it
    let said = saman::lock(&check.said).take().unwrap_or_default();
    assert!(
        said.contains("slow-task"),
        "the stall names the task: {said}"
    );
}
