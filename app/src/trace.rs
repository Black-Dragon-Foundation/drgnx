//! Trace points: one log event each, with the time on the installed clock (`stund`), for `xtask measure` and the
//! tests to read from the log (`<state>/log/drgnx.log`).

/// A point in the editor's start and its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trace {
    /// The process started (`main`'s first line).
    ProcessStart,
    /// The first frame was committed to the compositor.
    FirstCommit,
    /// The compositor showed the first frame (its frame callback).
    FirstPresented,
    /// Nothing is left to do: the UI thread waits for an event.
    Idle,
    /// A window's scale changed (its display, a zoom): one layout.
    Scaled,
}

impl Trace {
    /// The name the log carries in its `point` field.
    pub const fn name(self) -> &'static str {
        match self {
            Trace::ProcessStart => "process-start",
            Trace::FirstCommit => "first-commit",
            Trace::FirstPresented => "first-presented",
            Trace::Idle => "idle",
            Trace::Scaled => "scaled",
        }
    }
}

/// The log's target for trace points.
pub const TARGET: &str = "drgnx::trace";

/// Record trace point T.
pub fn trace(t: Trace) {
    let ns = u64::try_from(stund::now().as_nanos()).unwrap_or(u64::MAX);
    tracing::info!(target: TARGET, point = t.name(), t_ns = ns);
}
