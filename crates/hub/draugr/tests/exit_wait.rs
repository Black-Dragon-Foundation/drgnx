//! `draugr::exit_wait`: a blocking wait for the end of a process is an event, with a bound.
//!
//! test-pattern: process (P): each case is a real child of this test (`sleep`), ended by a real signal. Every wait has a
//! bound that fails the test in seconds.

use std::os::fd::AsFd;
use std::time::Duration;

/// No wait for an end may take longer.
const LIMIT: Duration = Duration::from_secs(20);
/// A bound that must pass with the process still running.
const SHORT: Duration = Duration::from_millis(30);

fn child() -> std::process::Child {
    std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .expect("sleep starts")
}

#[test]
fn a_running_process_has_not_ended_when_the_bound_passes_and_has_when_it_is_killed() {
    let mut c = child();
    let pid = c.id() as i32;
    assert!(
        !draugr::exit_wait::ends(pid, Some(SHORT)).expect("watch"),
        "the process runs: the bound ends the wait"
    );
    c.kill().expect("kill");
    assert!(
        draugr::exit_wait::ends(pid, Some(LIMIT)).expect("watch"),
        "the end is seen, before it is reaped"
    );
    c.wait().expect("reap");
}

#[test]
fn a_process_that_is_gone_has_ended_at_once() {
    let mut c = child();
    let pid = c.id() as i32;
    c.kill().expect("kill");
    c.wait().expect("reap");
    assert!(draugr::exit_wait::ends(pid, Some(LIMIT)).expect("watch"));
}

#[test]
fn a_watch_is_readable_only_after_its_process_ends() {
    let mut c = child();
    let watch = draugr::exit_wait::Watch::of(c.id() as i32)
        .expect("watch")
        .expect("the process runs");
    assert_eq!(
        draugr::exit_wait::ready(&[watch.as_fd()], Some(SHORT)).expect("poll"),
        vec![false]
    );
    c.kill().expect("kill");
    assert_eq!(
        draugr::exit_wait::ready(&[watch.as_fd()], Some(LIMIT)).expect("poll"),
        vec![true]
    );
    c.wait().expect("reap");
}
