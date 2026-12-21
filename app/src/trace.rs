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

/// A handler or a frame that takes this long or longer is a stall (ms): the control-plane bound.
pub const STALL_MS: u32 = 100;

/// Who made a stall.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner {
    /// A registry command (its id).
    Command(String),
    /// The frame itself.
    Frame,
    /// An extension (its name).
    Extension(String),
}

/// One stall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stall {
    pub at_ns: u64,
    pub took_us: u64,
    pub owner: Owner,
}

/// The stalls of one owner in the ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ranked {
    pub owner: Owner,
    pub count: u32,
    pub worst_us: u64,
    pub total_us: u64,
}

/// A ring of the newest stalls. Its one writer is the UI thread.
#[derive(Clone, Debug)]
pub struct Stalls {
    cap: usize,
}

impl Stalls {
    pub fn new(cap: usize) -> Stalls {
        Stalls { cap }
    }

    /// Record a handler or a frame that took TOOK_US: the new version, or `None` under [`STALL_MS`] (stub).
    pub fn record(&mut self, _owner: Owner, _took_us: u64, _at_ns: u64) -> Option<u64> {
        Some(0)
    }

    /// The owners in the ring, the one with the most total time first (stub).
    pub fn ranked(&self) -> Vec<Ranked> {
        Vec::new()
    }

    /// How many stalls the ring dropped for its cap (stub).
    pub fn dropped(&self) -> u64 {
        self.cap as u64
    }

    /// The count of stalls recorded since the start (stub).
    pub fn version(&self) -> u64 {
        u64::MAX
    }
}

#[cfg(test)]
mod tests;
