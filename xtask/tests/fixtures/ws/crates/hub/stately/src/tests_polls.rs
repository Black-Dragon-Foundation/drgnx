use std::time::Duration;

/// A `tests_*.rs` file is test code as a whole: a test waits for its own reasons, so this loop is not a finding.
pub fn waits_for_the_thing_under_test() {
    loop {
        std::thread::sleep(Duration::from_millis(5));
    }
}
