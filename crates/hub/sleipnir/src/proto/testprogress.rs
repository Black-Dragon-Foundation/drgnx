//! What a test run has done so far, as a runner tells it in a `tests` frame (`docs/develop/sleipnir.md`, "Test progress").
//! The reader that makes it is `linux::testrun`; the hub keeps the latest one of each running job.

use serde::{Deserialize, Serialize};

/// A test run's progress: the tests ended, the total when the tool says it, and the tests running now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestProgress {
    /// The tests that ended (passed or not).
    #[serde(default)]
    pub ran: u32,
    /// How many the run will start; none until the tool says it.
    #[serde(default)]
    pub total: Option<u32>,
    /// The ended tests that did not pass.
    #[serde(default)]
    pub failed: u32,
    /// The tests the run left out.
    #[serde(default)]
    pub skipped: u32,
    /// The tests started and not ended, that the tool names.
    #[serde(default)]
    pub running: Vec<RunningTest>,
}

/// A test that has started and not ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningTest {
    /// The test's name, as the tool prints it (the binary, then the test).
    pub name: String,
    /// When the reader first saw it running, milliseconds since the epoch on the runner's clock.
    pub since_ms: u64,
    /// The tool calls it slow.
    #[serde(default)]
    pub slow: bool,
    /// The attempt it is on, when it is a retry (2 is the first retry).
    #[serde(default)]
    pub retry: Option<u32>,
}
