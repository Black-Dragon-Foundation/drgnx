//! The test harness's stall check: a hub that said "stalled:" in its stall file fails the test that started it. Pattern C
//! (handshake): the file's content is the only input.

use crate::support::{Hub, Root};
use std::panic::{AssertUnwindSafe, catch_unwind};

const LINE: &str = "late 12 ms; nothing\nstalled: late 300 ms; `the-task` held worker-0\n";

// a line that does not start with `stalled:` is a detail, not a stall; the first that does is the failure's text
#[test]
fn the_root_reads_a_stall_from_the_stall_file() {
    saman::entry(|b| {
        let root = Root::new(b);
        assert_eq!(root.stalled(b), None, "no file, no stall");
        eitri::fs::write(b, root.stall_file(), "late 12 ms; nothing\n").unwrap();
        assert_eq!(root.stalled(b), None, "a detail is no stall");
        eitri::fs::write(b, root.stall_file(), LINE).unwrap();
        let said = root.stalled(b);
        assert!(
            said.as_deref().is_some_and(|s| s.contains("the-task")),
            "{said:?}"
        );
    })
    .unwrap();
}

// the test fails when its hub ends: the hub's end names the stall
#[test]
fn a_hub_that_stalled_fails_its_test_at_its_end() {
    saman::entry(|b| {
        let root = Root::new(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &root.socket(b));
        eitri::fs::write(b, root.stall_file(), LINE).unwrap();
        let ended = catch_unwind(AssertUnwindSafe(|| hub.end(b)));
        assert!(ended.is_err(), "the hub's end passed a stall");
    })
    .unwrap();
}

// a hub dropped without its end fails the test that started it, and leaves no process behind
#[test]
fn a_hub_dropped_without_its_end_fails_its_test() {
    saman::entry(|b| {
        let root = Root::new(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &root.socket(b));
        let pid = hub.pid();
        let dropped = catch_unwind(AssertUnwindSafe(|| drop(hub)));
        assert!(dropped.is_err(), "a hub not ended passed");
        skuld::wait_until("the dropped hub's process is gone", 10, || {
            (unsafe { libc::kill(pid as i32, 0) } != 0).then_some(())
        });
    })
    .unwrap();
}
