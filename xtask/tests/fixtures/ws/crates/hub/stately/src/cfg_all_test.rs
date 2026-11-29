use std::time::Duration;

/// A module that is only there in a test build, under `all(test, …)`, is test code: its sleep in a loop is no poll.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    pub fn waits_for_the_thing_under_test() {
        loop {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
