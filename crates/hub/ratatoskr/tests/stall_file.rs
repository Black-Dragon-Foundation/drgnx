//! The test harness's stall check: a hub that said "stalled:" in its stall file fails the test that started it. Pattern C
//! (handshake): the file's content is the only input.

use crate::support::{Hub, Root};
use std::panic::{AssertUnwindSafe, catch_unwind};

const LINE: &str = "late 12 ms; nothing\nstalled: late 300 ms; `the-task` held worker-0\n";

// a line that does not start with `stalled:` is a detail, not a stall; the first that does is the failure's text
#[test]
fn the_root_reads_a_stall_from_the_stall_file() {
    let root = Root::new();
    assert_eq!(root.stalled(), None, "no file, no stall");
    eitri::fs::write(root.stall_file(), "late 12 ms; nothing\n").unwrap();
    assert_eq!(root.stalled(), None, "a detail is no stall");
    eitri::fs::write(root.stall_file(), LINE).unwrap();
    let said = root.stalled();
    assert!(
        said.as_deref().is_some_and(|s| s.contains("the-task")),
        "{said:?}"
    );
}

// the test fails when its hub ends: the hub's drop names the stall
#[test]
fn a_hub_that_stalled_fails_its_test_at_its_end() {
    let root = Root::new();
    let mut hub = Hub::start(&root, 1);
    hub.wait_ready(&root.socket());
    eitri::fs::write(root.stall_file(), LINE).unwrap();
    let ended = catch_unwind(AssertUnwindSafe(|| drop(hub)));
    assert!(ended.is_err(), "the hub's end passed a stall");
}
